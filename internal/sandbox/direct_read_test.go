//go:build unix

package sandbox

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

func put(t *testing.T, path, data string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(data), 0o600); err != nil {
		t.Fatal(err)
	}
}

func readText(t *testing.T, profile *Profile, path string, offset, limit int) (string, bool) {
	t.Helper()
	read, err := readFile(profile, path, offset, limit)
	switch {
	case err != nil:
		t.Fatal(err)
	case read.text != nil:
		return read.text.body(), read.text.cut
	}
	return read.directory.Stdout, read.directory.Truncated
}

func wantFailure(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatal(err, want)
	}
}

func TestDocumentSnapshot(t *testing.T) {
	profile := &Profile{Workspace: t.TempDir()}
	path := filepath.Join(profile.Workspace, "source.pdf")
	original := "%PDF-1.4\noriginal bytes"
	snapshot := func() *document {
		put(t, path, original)
		read, err := readFile(profile, "source.pdf", 1, 200)
		if err != nil || read.document == nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { testutil.Close(t, read.document.file) })
		return read.document
	}
	mutated := snapshot()
	put(t, path, "%PDF-1.4\nmutated and longer bytes")
	_, err := mutated.finish()
	wantFailure(t, err, "changed during reading")
	moved := snapshot()
	if err := os.Rename(path, filepath.Join(profile.Workspace, "moved.pdf")); err != nil {
		t.Fatal(err)
	}
	put(t, path, "%PDF-1.4\nreplacement bytes")
	if data, err := moved.finish(); err != nil || string(data) != original {
		t.Fatal(string(data), err)
	}
}

func TestReadLimits(t *testing.T) {
	profile := &Profile{Workspace: t.TempDir()}
	at := filepath.Join(profile.Workspace, "at.txt")
	put(t, at, "12345678")
	read, err := readFileWithLimit(profile, "at.txt", 1, 1, 8)
	if err != nil || !strings.HasPrefix(read.text.body(), "Version: "+digest([]byte("12345678"))+"\nRead-Range: 1-1\n1: 12345678") {
		t.Fatal(err)
	}
	_, err = readFileWithLimit(profile, "at.txt", 0, 1, 8)
	wantFailure(t, err, "offset must be positive")
	_, err = readFileWithLimit(profile, "at.txt", 1, 2001, 8)
	wantFailure(t, err, "limit must be 1..2000")
	put(t, filepath.Join(profile.Workspace, "over.txt"), "123456789")
	_, err = readFileWithLimit(profile, "over.txt", 1, 1, 8)
	wantFailure(t, err, "file exceeds the 8 byte read limit")
	for _, test := range []struct{ name, head, want string }{
		{"huge.txt", "", "file exceeds the 64 MiB read limit"},
		{"large.pdf", "%PDF-1.4\n", "document input exceeds 64 MiB"},
	} {
		path := filepath.Join(profile.Workspace, test.name)
		put(t, path, test.head)
		if err := os.Truncate(path, documents.MaxInputBytes+1); err != nil {
			t.Fatal(err)
		}
		_, err = readFile(profile, test.name, 1, 1)
		wantFailure(t, err, test.want)
	}
}

func TestReadDirectoryPages(t *testing.T) {
	root := t.TempDir()
	workspace := filepath.Join(root, "workspace")
	if err := os.Mkdir(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	profile := &Profile{Workspace: workspace}
	if body, cut := readText(t, profile, ".", 1, 20); !strings.Contains(body, "(empty directory)") || cut {
		t.Fatal(body)
	}
	_, err := readFile(profile, root, 1, 20)
	wantFailure(t, err, "outside the permitted tool roots")
	put(t, filepath.Join(workspace, "b.txt"), "body")
	if err := os.Mkdir(filepath.Join(workspace, "a-dir"), 0o700); err != nil {
		t.Fatal(err)
	}
	body, cut := readText(t, profile, ".", 1, 1)
	if !strings.Contains(body, "1: a-dir/") || strings.Contains(body, "b.txt") || strings.Contains(body, "Version:") || !cut {
		t.Fatal(body, cut)
	}
	if body, cut = readText(t, profile, ".", 2, 2); !strings.Contains(body, "2: b.txt") || cut {
		t.Fatal(body, cut)
	}
}

func TestReadRowsAndInvalidBytes(t *testing.T) {
	line := strings.Repeat("β", (maxRowBytes-4)/2)
	text := line + "\nnext\n"
	if body, end, cut := numberedRows(text, 1, 2); len(body) != maxRowBytes || body != "1: "+line+"\n" || end != 1 || !cut {
		t.Fatal(len(body), end, cut)
	}
	if body, end, cut := numberedRows(line+"x\n", 1, 1); body != "" || end != 0 || !cut {
		t.Fatal(len(body), end, cut)
	}
	if body, end, cut := numberedRows(text, 2, 1); body != "2: next\n" || end != 2 || cut {
		t.Fatal(body, end, cut)
	}
	profile := &Profile{Workspace: t.TempDir()}
	lines := ""
	for number := range 12 {
		lines += "line " + string(rune('a'+number)) + "\n"
	}
	put(t, filepath.Join(profile.Workspace, "lines"), lines)
	if body, cut := readText(t, profile, "lines", 8, 4); !strings.HasSuffix(body, "Read-Range: 8-11\n8: line h\n9: line i\n10: line j\n11: line k\n") || !cut {
		t.Fatal(body, cut)
	}
	large := strings.Repeat("x", 16<<20)
	for invalid, want := range map[string]string{"\x00": "binary files", "\xff": "not UTF-8"} {
		put(t, filepath.Join(profile.Workspace, "invalid.txt"), large+invalid)
		_, err := readFile(profile, "invalid.txt", 1, 1)
		wantFailure(t, err, want)
		wantFailure(t, err, "read supports UTF-8 text, PDF, DOCX")
	}
}

func TestLargeFilesReadAndEdit(t *testing.T) {
	profile := &Profile{Workspace: t.TempDir()}
	path := filepath.Join(profile.Workspace, "large.md")
	for _, size := range []int{1<<20 + 1, 16 << 20, 16<<20 + 2048} {
		tail := "needle\nβ\n"
		padding := size - len(tail)
		full := padding / 1024
		original := strings.Repeat(strings.Repeat("x", 1023)+"\n", full) + strings.Repeat("x", padding%1024) + tail
		first, version := full+1, digest([]byte(original))
		for _, batch := range []bool{false, true} {
			put(t, path, original)
			body, cut := readText(t, profile, "large.md", first, 2)
			if !strings.HasPrefix(body, "Version: "+version+"\n") || !strings.Contains(body, "needle\n") || !strings.HasSuffix(body, "β\n") || cut {
				t.Fatal(size, body[:120], cut)
			}
			operation := Operation{Kind: OpVerifiedEdit, Path: "large.md", OldText: "needle", NewText: "change",
				ExpectedSHA256: version, ReadStart: first, ReadEnd: first + 1}
			if batch {
				operation.Kind, operation.Edits = OpVerifiedEditBatch, []EditEntry{{OldText: "needle", NewText: "change"}}
				operation.OldText, operation.NewText = "", ""
			}
			if _, err := fileOperation(profile, operation); err != nil {
				t.Fatal(size, batch, err)
			}
			if got, _ := os.ReadFile(path); string(got) != strings.Replace(original, "needle", "change", 1) {
				t.Fatal(size, batch, "wrong content")
			}
		}
	}
	content := strings.Repeat("x", 1<<20+1)
	if _, err := fileOperation(profile, Operation{Kind: OpWrite, Path: "large.txt", Content: content}); err != nil {
		t.Fatal(err)
	}
	if got, _ := os.ReadFile(filepath.Join(profile.Workspace, "large.txt")); string(got) != content {
		t.Fatal(len(got))
	}
}

// The file tools refuse a denied path at the open call.
func TestFileToolsRefuseDeniedPaths(t *testing.T) {
	home, workspace := t.TempDir(), t.TempDir()
	lists := filepath.Join(home, ".spore/path-permissions.json")
	for _, directory := range []string{filepath.Join(home, ".ssh"), filepath.Dir(lists)} {
		if err := os.Mkdir(directory, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	key := filepath.Join(home, ".ssh/id_rsa")
	put(t, key, "PRIVATE-KEY-CONTENT")
	put(t, lists, "{}")
	put(t, filepath.Join(workspace, "open.txt"), "open content")
	put(t, filepath.Join(workspace, ".env"), "TOKEN=secret")
	profile := &Profile{Workspace: workspace, HostPaths: true, DenyHome: home}
	read := func(path string) error {
		_, err := readFile(profile, path, 1, 200)
		return err
	}
	write := func(path, content string) error {
		_, err := fileOperation(profile, Operation{Kind: OpWrite, Path: path, Content: content})
		return err
	}
	err := read(key)
	wantFailure(t, err, `deny_read rule "~/.ssh/**"`)
	wantFailure(t, err, ".ssh/id_rsa")
	if reason := err.Error(); strings.Contains(reason, "PRIVATE-KEY-CONTENT") || strings.Contains(reason, "19 bytes") {
		t.Fatal(reason)
	}
	wantFailure(t, write(key, "overwritten"), "deny_read")
	wantFailure(t, read(".env"), "**/.env")
	if err := read("open.txt"); err != nil {
		t.Fatal(err)
	}
	if err := read(lists); err != nil {
		t.Fatal(err)
	}
	_, err = fileOperation(profile, Operation{Kind: OpVerifiedEdit, Path: lists, OldText: "{}", NewText: "[]",
		ExpectedSHA256: digest([]byte("{}")), ReadStart: 1, ReadEnd: 1})
	wantFailure(t, err, "deny_write rule")
	if err := write("new.txt", "hello"); err != nil {
		t.Fatal(err)
	}

	// A link that changes after the path check is refused at the open call.
	link := filepath.Join(workspace, "swap.txt")
	if err := os.Symlink(filepath.Join(workspace, "open.txt"), link); err != nil {
		t.Fatal(err)
	}
	if _, err := ResolvePath(profile, "swap.txt", false); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(link); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(key, link); err != nil {
		t.Fatal(err)
	}
	wantFailure(t, read("swap.txt"), "deny_read")
	_, err = openForRead(profile, key)
	wantFailure(t, err, "deny_read")

	// A hard link is a documented limit: the path check cannot see the target.
	hard := filepath.Join(workspace, "hard.txt")
	if err := os.Link(key, hard); err == nil {
		if body, _ := readText(t, profile, "hard.txt", 1, 1); !strings.Contains(body, "PRIVATE-KEY-CONTENT") {
			t.Fatal(body)
		}
	}
	for path, want := range map[string]string{key: "PRIVATE-KEY-CONTENT", lists: "{}", filepath.Join(workspace, ".env"): "TOKEN=secret"} {
		if got, _ := os.ReadFile(path); string(got) != want {
			t.Fatal(path, "changed")
		}
	}

	first, err := profile.denyMatcher()
	second, err2 := profile.denyMatcher()
	if err != nil || err2 != nil || first != second {
		t.Fatal("the matcher was compiled again", err, err2)
	}
	encoded, err := json.Marshal(Profile{Workspace: workspace, DenyHome: home, DenyPaths: new(policy.DefaultDenyPaths())})
	var back Profile
	if err != nil || json.Unmarshal(encoded, &back) != nil || back.DenyHome != home || !back.DenyPaths.Equal(policy.DefaultDenyPaths()) {
		t.Fatal(err)
	}
	profile.DenyPaths = &policy.DenyPaths{}
	if err := read(key); err != nil {
		t.Fatal("an empty list still denies", err)
	}
}
