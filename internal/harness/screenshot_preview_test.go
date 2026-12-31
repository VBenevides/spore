package harness

import (
	"bytes"
	"image"
	"image/png"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestScreenshotsGoToTheBrowserFolder(t *testing.T) {
	workspace := t.TempDir()
	place := func(path string) string {
		command, err := placeScreenshot(workspace, jsontext.Value(`{"command":"screenshot","path":`+string(mustJSON(path))+`}`))
		must(t, err)
		got, _ := stringMember(members(command), "path")
		return got
	}
	// Only the name of the path counts.
	for path, want := range map[string]string{
		"page.png": "page.png", "/etc/passwd": "passwd.png", "../../a/shot.jpg": "shot.png",
		"..": "screenshot.png", "/": "screenshot.png",
	} {
		if got := place(path); got != BrowserUseDirectory+"/"+want {
			t.Error(path, got)
		}
	}
	// An existing file is kept, and an old one is removed.
	folder := filepath.Join(workspace, BrowserUseDirectory)
	old := filepath.Join(folder, "old.png")
	must(t, os.WriteFile(filepath.Join(folder, "page.png"), nil, 0o600))
	must(t, os.WriteFile(old, nil, 0o600))
	past := time.Now().Add(-(DownloadsMaxAgeHours + 1) * time.Hour)
	must(t, os.Chtimes(old, past, past))
	if got := place("page.png"); got != BrowserUseDirectory+"/page-1.png" {
		t.Error(got)
	}
	if _, err := os.Stat(old); !os.IsNotExist(err) {
		t.Error(err)
	}
	// A link is refused, so the files behind it stay.
	outside := filepath.Join(workspace, "docs")
	must(t, os.Mkdir(outside, 0o700))
	must(t, os.RemoveAll(folder))
	must(t, os.Symlink(outside, folder))
	if _, err := placeScreenshot(workspace, jsontext.Value(`{"command":"screenshot","path":"a.png"}`)); err == nil {
		t.Error("a linked folder is accepted")
	}
}

func TestScreenshotIsKeptAsASessionImage(t *testing.T) {
	defaults := DefaultConfig()
	config := &defaults
	config.Workspace, config.StateDir = t.TempDir(), t.TempDir()
	var data bytes.Buffer
	must(t, png.Encode(&data, image.NewRGBA(image.Rect(0, 0, 4, 4))))
	must(t, os.WriteFile(filepath.Join(config.Workspace, "shot.png"), data.Bytes(), 0o600))

	tool := &BrowserUse{config: config, sessionID: func() string { return "s1" }}
	keep := func(command, answer string) string {
		return tool.keepScreenshot(jsontext.Value(command), jsontext.Value(answer))
	}
	label := keep(`{"command":"screenshot","path":"shot.png"}`, `{"ok":true}`)
	if !strings.HasPrefix(label, SessionImagePrefix+"s1/") {
		t.Fatal(label)
	}
	images := filepath.Join(config.SessionsDir(), "s1", "images")
	entries, err := os.ReadDir(images)
	must(t, err)
	if len(entries) != 1 || entries[0].Name() != filepath.Base(label) {
		t.Fatal(entries)
	}
	if part, err := LoadAttachment(config, "s1", label); err != nil || part.MediaType != "image/png" {
		t.Fatal(part.MediaType, err)
	}
	// Nothing else gets a preview.
	for name, got := range map[string]string{
		"failed":  keep(`{"command":"screenshot","path":"shot.png"}`, `{"ok":false}`),
		"read":    keep(`{"command":"read"}`, `{"ok":true}`),
		"outside": keep(`{"command":"screenshot","path":"/etc/hostname"}`, `{"ok":true}`),
		"missing": keep(`{"command":"screenshot","path":"none.png"}`, `{"ok":true}`),
	} {
		if got != "" {
			t.Error(name, got)
		}
	}
	// The model gets the picture of the page after the command, and no file stays.
	must(t, os.WriteFile(filepath.Join(config.Workspace, "view.png"), data.Bytes(), 0o600))
	tool.screen.Store(nil)
	if got := keep(`{"command":"click","view":"view.png"}`, `{"ok":false}`); !strings.HasPrefix(got, SessionImagePrefix+"s1/") {
		t.Fatal(got)
	}
	if part, ok := tool.Screen(); !ok || part.MediaType != "image/png" {
		t.Fatal(part.MediaType, ok)
	}
	if _, err := os.Stat(filepath.Join(config.Workspace, "view.png")); !os.IsNotExist(err) {
		t.Error(err)
	}
	asked := members(askForView(config.Workspace, jsontext.Value(`{"command":"click"}`)))
	if got, _ := stringMember(asked, "view"); got != BrowserUseDirectory+"/view.png" {
		t.Error(got)
	}

	// A reopened session shows the preview and the input of the call.
	output := `{"answer":{"ok":true},"preview":"` + label + `","source":"untrusted browser adapter output"}`
	if got := protocol.ScreenshotPreview("read", output); got != nil {
		t.Error(got)
	}
	records := []jsontext.Value{
		jsontext.Value(`{"type":"assistant","message":{"role":"assistant","text":"","tool_calls":[{"id":"c","name":"browser_use","arguments":{"action":"run","command":{"command":"screenshot","path":"shot.png"}}}]}}`),
		jsontext.Value(`{"type":"tool_intent","id":"c","name":"browser_use"}`),
		jsontext.Value(`{"type":"tool_outcome","id":"c","message":{"role":"tool","text":` + string(mustJSON(output)) + `}}`),
	}
	pieces := renderPage(records, 1, PageTimer{})
	last := pieces[len(pieces)-1]
	if len(last.images) != 1 || last.images[0] != label || !strings.Contains(last.text, "\ninput: {") || !strings.Contains(last.text, "\noutput: ") {
		t.Fatalf("%q %v", last.text, last.images)
	}
}
