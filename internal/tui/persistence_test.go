package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"unicode/utf8"
)

func TestStateSearchResolutionOrder(t *testing.T) {
	cases := []struct {
		search StateSearch
		want   string
	}{
		{StateSearch{Explicit: "/state", XDGDataHome: "/xdg", Home: "/home", Temp: "/tmp"}, "/state"},
		{StateSearch{XDGDataHome: "/xdg", Home: "/home", Temp: "/tmp"}, "/xdg/spore"},
		{StateSearch{Home: "/home", Temp: "/tmp"}, "/home/.local/share/spore"},
		{StateSearch{Temp: "/tmp"}, "/tmp/spore"},
		{StateSearch{}, ""},
	}
	for _, c := range cases {
		if got := c.search.Resolve(); got != c.want {
			t.Fatalf("Resolve() = %q, want %q", got, c.want)
		}
	}
}

func TestBoundedTextHistoryAndWorkspaceKey(t *testing.T) {
	text := "ab界cd\x1b"
	bounded := BoundedText(text, 4)
	if !utf8.ValidString(bounded) || len(bounded) > 4 || bounded != "ab" {
		t.Fatal(bounded)
	}
	if BoundedText("abc"+strings.Repeat("界", 8), 5) != "abc" {
		t.Fatal("boundary cut")
	}
	var history []string
	for range 130 {
		history = rememberHistory(history, "same")
	}
	if len(history) != 1 || history[0] != "same" {
		t.Fatal("consecutive duplicate not collapsed", len(history))
	}
	for i := range 110 {
		history = rememberHistory(history, strings.Repeat("x", i+1))
	}
	if len(history) > MaxHistory {
		t.Fatal("history count", len(history))
	}
	total := 0
	for _, entry := range history {
		total += len(entry)
	}
	if total > MaxHistoryBytes {
		t.Fatal("history bytes", total)
	}
	root := t.TempDir()
	link := filepath.Join(root, "link")
	if e := os.Symlink(root, link); e == nil {
		if WorkspaceKey(link) != WorkspaceKey(root) {
			t.Fatal("canonical workspace key", WorkspaceKey(link), WorkspaceKey(root))
		}
	}
	long := filepath.Join(root, strings.Repeat("a", MaxWorkspaceKeyBytes))
	key := WorkspaceKey(long)
	if len(key) != 17 || key[0] != '#' {
		t.Fatal("long key", key)
	}
	if WorkspaceKey(long) != key {
		t.Fatal("unstable long key")
	}
}

func TestPersistenceRoundTripAndBounds(t *testing.T) {
	root := t.TempDir()
	first := filepath.Join(root, "one")
	second := filepath.Join(root, "two")
	if e := os.Mkdir(first, 0o700); e != nil {
		t.Fatal(e)
	}
	if e := os.Mkdir(second, 0o700); e != nil {
		t.Fatal(e)
	}
	store := LoadPersistenceAt(root)
	if !store.Enabled() || store.SetSession("SessionAAA") != true || store.SetSession("bad/session") {
		t.Fatal("session setup")
	}
	store.Remember("first")
	store.Remember("first")
	store.Remember("second")
	if got := store.History(); len(got) != 2 || got[0] != "first" || got[1] != "second" {
		t.Fatal(got)
	}
	store.SetWorkspace(first)
	if e := store.SaveDraft("one draft"); e != nil {
		t.Fatal(e)
	}
	store.SetWorkspace(second)
	if e := store.SaveDraft("two draft"); e != nil {
		t.Fatal(e)
	}
	reloaded := LoadPersistenceAt(root)
	if reloaded.SetWorkspace(first) != "one draft" || reloaded.SetWorkspace(second) != "two draft" {
		t.Fatal("draft roundtrip")
	}
	if !reloaded.SetSession("SessionAAA") || len(reloaded.History()) != 2 {
		t.Fatal("history roundtrip")
	}
	info, e := os.Stat(filepath.Join(root, PersistenceFileName))
	if e != nil || info.Mode().Perm() != 0o600 {
		t.Fatal("state mode", info, e)
	}
	reloaded.SetWorkspace(first)
	if e := reloaded.ClearDraft(); e != nil {
		t.Fatal(e)
	}
	if reloaded.SetWorkspace(first) != "" {
		t.Fatal("cleared draft still present")
	}
}

func TestPersistenceRejectsUnsafeTargetsAndShrinks(t *testing.T) {
	root := t.TempDir()
	target := filepath.Join(root, "target.json")
	if e := os.WriteFile(target, []byte("{}"), 0o600); e != nil {
		t.Fatal(e)
	}
	link := filepath.Join(root, "link.json")
	if e := os.Symlink(target, link); e != nil {
		t.Fatal(e)
	}
	if _, _, e := ReadPrivateBytes(link, 100); e == nil {
		t.Fatal("symlink read accepted")
	}
	if e := WritePrivateAtomic(link, []byte("x")); e == nil {
		t.Fatal("symlink write accepted")
	}
	public := filepath.Join(root, "public.json")
	if e := os.WriteFile(public, []byte("{}"), 0o600); e != nil {
		t.Fatal(e)
	}
	if e := os.Chmod(public, 0o644); e != nil {
		t.Fatal(e)
	}
	if _, _, e := ReadPrivateBytes(public, 100); e == nil {
		t.Fatal("group-readable file accepted")
	}
	if bytes, ok, e := ReadPrivateBytes(filepath.Join(root, "missing.json"), 100); e != nil || ok || bytes != nil {
		t.Fatal("missing file", bytes, ok, e)
	}
	large := filepath.Join(root, "large.json")
	if e := os.WriteFile(large, []byte(strings.Repeat("x", 200)), 0o600); e != nil {
		t.Fatal(e)
	}
	if _, ok, e := ReadPrivateBytes(large, 100); e != nil || ok {
		t.Fatal("oversized file accepted", ok, e)
	}
	if e := WritePrivateAtomic(filepath.Join(root, "deep", "nested", "state.json"), []byte("ok")); e != nil {
		t.Fatal(e)
	}
	if info, e := os.Stat(filepath.Join(root, "deep")); e != nil || info.Mode().Perm()&0o077 != 0 {
		t.Fatal("directory not private", info, e)
	}
	// Version 1 keeps drafts and drops flat history.
	old := map[string]any{"version": 1, "history": []string{"old"}, "drafts": map[string]string{"key": "draft"}}
	raw, _ := json.Marshal(old)
	if _, _, e := WritePrivateBytesForTest(filepath.Join(root, "v1.json"), raw); e != nil {
		t.Fatal(e)
	}
	v1 := loadPersistenceFile(filepath.Join(root, "v1.json"))
	if len(v1.histories) != 0 || v1.drafts["key"] != "draft" {
		t.Fatal("v1 parse", v1.histories, v1.drafts)
	}
	// A store over the file bound drops old data instead of writing it.
	store := LoadPersistenceAt(root)
	store.path = filepath.Join(root, "shrink.json")
	store.SetSession("SessionAAA")
	store.SetWorkspace(root)
	store.drafts = map[string]string{}
	for i := range 40 {
		store.drafts["key"+strings.Repeat("x", i%5+1)+string(rune('a'+i%26))] = strings.Repeat("x", 10*1024)
	}
	store.current = sortedDraftKeys(store.drafts)[0]
	store.drafts[store.current] = strings.Repeat("y", 10*1024)
	if e := store.Save(); e != nil {
		t.Fatal("shrink failed", e)
	}
	bytes, ok, e := ReadPrivateBytes(filepath.Join(root, "shrink.json"), MaxPersistenceBytes)
	if e != nil || !ok || len(bytes) > MaxPersistenceBytes {
		t.Fatal("shrink output", len(bytes), ok, e)
	}
	var disk map[string]jsontext.Value
	if e := json.Unmarshal(bytes, &disk); e != nil {
		t.Fatal(e)
	}
	if string(disk["version"]) != "2" {
		t.Fatal("version", string(disk["version"]))
	}
}

func WritePrivateBytesForTest(path string, bytes []byte) (int, bool, error) {
	if e := WritePrivateAtomic(path, bytes); e != nil {
		return 0, false, e
	}
	read, ok, e := ReadPrivateBytes(path, len(bytes)+1)
	if e != nil {
		return 0, false, e
	}
	return len(read), ok, nil
}

func TestPersistenceWriteFailureClosesStore(t *testing.T) {
	root := t.TempDir()
	blocked := filepath.Join(root, "blocked")
	if e := os.WriteFile(blocked, []byte("x"), 0o600); e != nil {
		t.Fatal(e)
	}
	store := LoadPersistenceAt(blocked)
	if store.Enabled() {
		t.Fatal("file as state directory enabled")
	}
	if e := store.SaveDraft("draft"); e != nil {
		t.Fatal("disabled store should ignore save", e)
	}
	// A closed store after a failed write refuses later saves.
	bad := LoadPersistenceAt(root)
	blockedTarget := filepath.Join(root, "bad-target")
	if e := os.Mkdir(blockedTarget, 0o700); e != nil {
		t.Fatal(e)
	}
	bad.path = blockedTarget
	bad.SetWorkspace(root)
	if e := bad.SaveDraft("x"); e == nil || bad.Enabled() {
		t.Fatal("write to directory target did not close store", e, bad.Enabled())
	}
	if _, _, e := ReadPrivateBytes(filepath.Join(root, "does-not-exist"), 10); e != nil {
		t.Fatal(e)
	}
	_ = invalidState
}
