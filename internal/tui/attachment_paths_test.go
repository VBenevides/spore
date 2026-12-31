//go:build unix

package tui

import (
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"encoding/json/jsontext"
)

func TestWorkspaceImageFallback(t *testing.T) {
	a, _, workspace, _ := attachApp(t)
	delete(a.state.Snapshot, "state_dir")
	outside := t.TempDir()
	link := filepath.Join(workspace, ".spore")
	if err := os.Symlink(outside, link); err != nil {
		t.Fatal(err)
	}
	_, err := a.attachImageBytes([]byte(pngMagic), workspace)
	if err == nil || err.Error() != "session image path is not a real directory" {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(outside, "attachments")); !os.IsNotExist(err) {
		t.Fatal(err)
	}
	if err := os.Remove(link); err != nil {
		t.Fatal(err)
	}
	if _, err := a.attachImageBytes([]byte(pngMagic), workspace); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{".spore", ".spore/attachments", a.attachments[0]} {
		info, err := os.Stat(filepath.Join(workspace, path))
		if err != nil || info.Mode().Perm()&0o077 != 0 {
			t.Fatal(path, info, err)
		}
	}
}

func TestSymlinkedWorkspaceKeepsThePastedLabel(t *testing.T) {
	a, _, _, _ := attachApp(t)
	root := t.TempDir()
	real := filepath.Join(root, "real")
	if err := os.MkdirAll(filepath.Join(real, "actual"), 0o700); err != nil {
		t.Fatal(err)
	}
	writeImage(t, filepath.Join(real, "actual", "screen.png"), pngMagic)
	workspace := filepath.Join(root, "workspace")
	for link, target := range map[string]string{filepath.Join(real, "shots"): "actual", workspace: real} {
		if err := os.Symlink(target, link); err != nil {
			t.Fatal(err)
		}
	}
	a.state.Snapshot["workspace"] = jsontext.Value(`"` + workspace + `"`)
	paste(a, filepath.Join(workspace, "shots", "screen.png"))
	if !slices.Equal(a.attachments, []string{"shots/screen.png"}) {
		t.Fatal(a.attachments, a.state.Notes)
	}
}

func TestSessionImagesDirRefusesUnsafeFields(t *testing.T) {
	a, _, _, state := attachApp(t)
	quoted := `"` + state + `"`
	for _, fields := range [][2]string{
		{"", `"s1"`}, {quoted, ""}, {`""`, `"s1"`}, {quoted, `7`}, {quoted, `""`}, {quoted, `"has space"`},
		{quoted, `"../escape"`}, {quoted, `"slash/name"`}, {quoted, `".hidden"`}, {quoted, `"` + strings.Repeat("x", 81) + `"`},
	} {
		a.state.Snapshot = map[string]jsontext.Value{}
		for index, key := range []string{"state_dir", "session"} {
			if fields[index] != "" {
				a.state.Snapshot[key] = jsontext.Value(fields[index])
			}
		}
		if path, ok := a.state.SessionImagesDir(); ok {
			t.Fatal(fields, path)
		}
	}
}

func TestSessionImageStorageIsOwnerOnly(t *testing.T) {
	a, _, workspace, _ := attachApp(t)
	label, err := a.attachImageBytes([]byte(pngMagic), workspace)
	if err != nil {
		t.Fatal(err)
	}
	name, found := strings.CutPrefix(label, "spore-session://"+a.state.Session()+"/")
	if !found || len(name) != 68 || !strings.HasSuffix(name, ".png") {
		t.Fatal(label)
	}
	directory, _ := a.state.SessionImagesDir()
	for path, mode := range map[string]os.FileMode{directory: 0o700, filepath.Join(directory, name): 0o600} {
		info, err := os.Stat(path)
		if err != nil || info.Mode().Perm() != mode {
			t.Fatal(path, info, err)
		}
	}
	again, err := a.attachImageBytes([]byte(pngMagic), workspace)
	entries, _ := os.ReadDir(directory)
	if err != nil || again != label || len(entries) != 1 || len(a.attachments) != 1 {
		t.Fatal(again, err, entries, a.attachments)
	}
}
