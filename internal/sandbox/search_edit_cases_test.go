//go:build unix

package sandbox

import (
	"container/list"
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func searchRun(t *testing.T, profile *Profile, operation Operation) (map[string]any, error) {
	t.Helper()
	operation.Kind = OpSearch
	if operation.SearchKind == "" {
		operation.SearchKind = SearchText
	}
	if operation.Path == "" {
		operation.Path = "."
	}
	operation.Limit = 50
	output, err := runSearch(profile, operation, stopped(context.Background()))
	if err != nil {
		return nil, err
	}
	var value map[string]any
	if err := json.Unmarshal([]byte(output.Stdout), &value); err != nil {
		t.Fatal(err)
	}
	return value, nil
}

func hits(t *testing.T, profile *Profile, operation Operation) []any {
	t.Helper()
	value, err := searchRun(t, profile, operation)
	if err != nil {
		t.Fatal(err)
	}
	matches, _ := value["matches"].([]any)
	return matches
}

func TestSearchPreviewAndUnicode(t *testing.T) {
	if got := preview(strings.Repeat("β", 5000) + "needle"); got != strings.Repeat("β", 500)+"... [truncated]" {
		t.Error(len(got))
	}
	root := t.TempDir()
	put(t, root+"/café.txt", "préfixe café 🙂 suffixe\nno match here\ncafé encore\n")
	profile := &Profile{Workspace: root}
	found := hits(t, profile, Operation{Query: "café"})
	if len(found) != 2 {
		t.Fatal(found)
	}
	for index, want := range []string{"préfixe café 🙂 suffixe", "café encore"} {
		match := found[index].(map[string]any)
		if match["text"] != want || match["line"] != float64(2*index+1) {
			t.Error(match)
		}
	}
	if files := hits(t, profile, Operation{Query: "café", SearchKind: SearchFiles}); len(files) != 1 || files[0].(map[string]any)["path"] != "café.txt" {
		t.Error(files)
	}
}

func TestSearchCacheFollowsTheFile(t *testing.T) {
	root := t.TempDir()
	path := root + "/file"
	profile := &Profile{Workspace: root}
	found := func(query string) int { return len(hits(t, profile, Operation{Query: query})) }
	put(t, path, "first needle\n")
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if found("first") != 1 {
		t.Fatal("no first match")
	}
	// The same length and the restored time of change must not give old text.
	put(t, path, "other needle\n")
	if err := os.Chtimes(path, info.ModTime(), info.ModTime()); err != nil {
		t.Fatal(err)
	}
	if found("first") != 0 || found("other") != 1 {
		t.Error("stale content")
	}
	testutil.Check(t, os.Remove(path))
	if found("needle") != 0 {
		t.Error("a deleted file")
	}
}

func TestContentCacheEvictsTheLeastRecentlyUsed(t *testing.T) {
	cache := &contentCache{entries: map[string]*list.Element{}, order: list.New()}
	now := time.Now()
	stamp := func(n int64) contentStamp { return contentStamp{modified: syscall.Timespec{Sec: n}, size: 4} }
	has := func(path string, n int64) bool {
		_, ok := cache.get(path, stamp(n), now)
		return ok
	}
	for index := range cacheEntryLimit {
		cache.put("k"+strings.Repeat("x", index), "text", stamp(1), now)
	}
	if !has("k", 1) {
		t.Fatal("no first entry")
	}
	cache.put("new", "text", stamp(2), now)
	if has("kx", 1) || !has("k", 1) || !has("new", 2) || cache.order.Len() != cacheEntryLimit || cache.bytes != 4*cacheEntryLimit {
		t.Error("eviction", cache.order.Len(), cache.bytes)
	}
}

func TestSearchSkipsDeniedContent(t *testing.T) {
	root := t.TempDir()
	put(t, root+"/open.txt", "needle here\n")
	put(t, root+"/.env", "needle secret\n")
	home := t.TempDir()
	profile := &Profile{Workspace: root, HostPaths: true, DenyHome: home}
	value, err := searchRun(t, profile, Operation{Query: "needle"})
	if err != nil {
		t.Fatal(err)
	}
	matches := value["matches"].([]any)
	if len(matches) != 1 || matches[0].(map[string]any)["path"] != "open.txt" || value["skipped_files"].(float64) < 1 {
		t.Error(value)
	}
	listed := hits(t, profile, Operation{Query: "", SearchKind: SearchFiles})
	if text, _ := json.Marshal(listed); !strings.Contains(string(text), "open.txt") || strings.Contains(string(text), ".env") {
		t.Error(string(text))
	}

	folder(t, home+"/.ssh")
	folder(t, home+"/.spore/auth")
	put(t, home+"/.ssh/id_rsa", "needle private\n")
	put(t, home+"/.spore/auth/auth.json", "needle token\n")
	put(t, home+"/.spore/config.yml", "needle config\n")
	profile.Workspace = home
	value, err = searchRun(t, profile, Operation{Query: "needle", Path: home})
	if err != nil {
		t.Fatal(err)
	}
	text, _ := json.Marshal(value)
	if !strings.Contains(string(text), ".spore/config.yml") {
		t.Error(string(text))
	}
	for _, secret := range []string{"id_rsa", "auth.json", "needle private", "needle token"} {
		if strings.Contains(string(text), secret) {
			t.Error("shown", secret)
		}
	}
	if _, err := searchRun(t, profile, Operation{Query: "x", Path: home + "/.ssh"}); err == nil || !strings.Contains(err.Error(), "permanently denied") {
		t.Error(err)
	}
}

// editBytes runs one edit of the file "file" and gives the new content.
func editBytes(t *testing.T, content string, operation Operation) (*preparedEdit, string) {
	t.Helper()
	profile := &Profile{Workspace: t.TempDir()}
	put(t, profile.Workspace+"/file", content)
	operation.Path, operation.ExpectedSHA256 = "file", digest([]byte(content))
	prepared, err := prepareEdit(profile, operation)
	if err != nil {
		t.Fatal(err)
	}
	defer unlock(prepared.verified.file)
	if err := prepared.commit(); err != nil {
		t.Fatal(err)
	}
	return prepared, contents(profile.Workspace + "/file")
}

func TestEditPreviews(t *testing.T) {
	prepared, edited := editBytes(t, "head\nold\nmiddle\nremove\ntail\n", Operation{
		Kind: OpVerifiedEditBatch, Edits: []EditEntry{{OldText: "remove\n"}, {OldText: "old", NewText: "α\n🦀"}}, ReadStart: 1, ReadEnd: 5})
	want := "Version: " + digest([]byte("head\nα\n🦀\nmiddle\ntail\n")) + "\nChanged-Range: 2-3\n2: α\n3: 🦀\nChanged-Range: 5-5\n5: tail\nCarried-Range: 1-1\nCarried-Range: 4-5"
	if edited != "head\nα\n🦀\nmiddle\ntail\n" || prepared.preview != want || len(prepared.spans) != 2 ||
		prepared.spans[0] != [2]int{4, 4} || prepared.spans[1] != [2]int{2, 2} {
		t.Error(edited, prepared.spans, prepared.preview)
	}
	for _, row := range []struct {
		text string
		at   int
		want string
	}{{"one\n", 4, "Changed-Range: 1-1\n1: one"}, {"", 0, "Changed-Range: 1-0"}, {"joined", 3, "Changed-Range: 1-1\n1: joined"}} {
		if got := changedPreview(row.text, [][2]int{{row.at, row.at}}); !strings.HasSuffix(got, row.want) {
			t.Error(got)
		}
	}
	long := "visible\n" + strings.Repeat("🦀", previewBytes) + "\nlast"
	got := changedPreview(long, [][2]int{{0, len(long)}})
	if len(got) > previewBytes || !strings.Contains(got, "Changed-Range: 1-1\n1: visible") || strings.Contains(got, "\n2:") || !strings.Contains(got, "Preview omitted:") {
		t.Error(len(got))
	}
	long = strings.Repeat("x\n", previewBytes)
	if got := changedPreview(long, [][2]int{{0, len(long)}}); len(got) > previewBytes || !strings.Contains(got, "Preview omitted:") {
		t.Error(len(got))
	}
	prepared, edited = editBytes(t, "", Operation{Kind: OpVerifiedEdit, NewText: "hello\n", ReadStart: 1})
	if edited != "hello\n" || prepared.spans[0] != [2]int{1, 1} || !strings.HasSuffix(prepared.preview, "Changed-Range: 1-1\n1: hello") {
		t.Error(edited, prepared.preview)
	}
}

func TestEditsHaveNoSizeOrCountLimit(t *testing.T) {
	large := strings.Repeat("x", 16*mib+1)
	if _, edited := editBytes(t, "old", Operation{Kind: OpVerifiedEdit, OldText: "old", NewText: large, ReadStart: 1, ReadEnd: 1}); edited != large {
		t.Error(len(edited))
	}
	var original strings.Builder
	var edits []EditEntry
	for i := range 65 {
		line := "line " + strings.Repeat("i", i) + ".\n"
		original.WriteString(line)
		edits = append(edits, EditEntry{OldText: "line " + strings.Repeat("i", i) + ".\n", NewText: strings.Repeat("x", 17*1024)})
	}
	prepared, edited := editBytes(t, original.String(), Operation{Kind: OpVerifiedEditBatch, Edits: edits, ReadStart: 1, ReadEnd: 65})
	if len(prepared.spans) != 65 || edited != strings.Repeat("x", 65*17*1024) {
		t.Error(len(prepared.spans), len(edited))
	}
	if checkBatchSize(nil) == nil || checkBatchSize([]EditEntry{{NewText: "new"}}) == nil {
		t.Error("an empty batch or old_text")
	}
}

func TestEditBackupAndRestore(t *testing.T) {
	open := func(content string) (*verifiedFile, string) {
		profile := &Profile{Workspace: t.TempDir()}
		put(t, profile.Workspace+"/file", content)
		verified, err := openVerified(profile, "file", digest([]byte(content)))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { unlock(verified.file) })
		return verified, profile.Workspace
	}
	short := func(file *os.File, data []byte) error {
		testutil.Write(t, file, data[:4])
		return syscall.ENOSPC
	}
	verified, root := open("old contents that are long\n")
	err := verified.commit("new contents\n", short)
	if err == nil || !strings.Contains(err.Error(), "original file was restored") || contents(root+"/file") != "old contents that are long\n" {
		t.Error(err)
	}
	if _, err := os.Stat(root + "/.file.spore-edit-backup"); !errors.Is(err, os.ErrNotExist) {
		t.Error("the backup stays")
	}

	verified, root = open("original\n")
	writable := verified.file
	readOnly, err := os.Open(root + "/file")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, readOnly)
	verified.file = readOnly
	err = verified.commit("changed\n", writeAll)
	verified.file = writable
	if err == nil || !strings.Contains(err.Error(), "Recovery copy") || contents(root+"/.file.spore-edit-backup") != "original\n" {
		t.Error(err)
	}

	verified, root = open("one\ntwo\nthree\n")
	testutil.Check(t, os.Chmod(root+"/file", 0o640))
	if err := verified.commit("x\n", writeAll); err != nil || contents(root+"/file") != "x\n" {
		t.Error(err)
	}
	info, err := os.Stat(root + "/file")
	if _, backupErr := os.Stat(root + "/.file.spore-edit-backup"); err != nil || info.Mode().Perm() != 0o640 || !errors.Is(backupErr, os.ErrNotExist) {
		t.Error(info.Mode(), backupErr)
	}

	// An abrupt stop leaves the backup with the original bytes.
	verified, root = open("keep me\n")
	if backup := verified.writeBackup(); backup != root+"/.file.spore-edit-backup" || contents(backup) != "keep me\n" || verified.writeBackup() != "" {
		t.Error(backup)
	}

	// An explicit unlock also releases a lock that a copy of the descriptor holds.
	verified, root = open("fixture")
	copied, err := syscall.Dup(int(verified.file.Fd()))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { testutil.Check(t, syscall.Close(copied)) }()
	other, err := os.OpenFile(root+"/file", os.O_RDWR, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, other)
	lock := func() error { return syscall.Flock(int(other.Fd()), syscall.LOCK_EX|syscall.LOCK_NB) }
	if lock() == nil {
		t.Error("no lock")
	}
	unlock(verified.file)
	if err := lock(); err != nil {
		t.Error(err)
	}
}
