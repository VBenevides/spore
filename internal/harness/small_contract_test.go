package harness

import (
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestApprovalModeRoundTripAndFailClosed(t *testing.T) {
	state := t.TempDir()
	check := func(want policy.ApprovalMode) {
		t.Helper()
		if got := LoadApprovalMode(state); got != want {
			t.Fatal(got, want)
		}
	}
	check(policy.ApprovalLax)
	for _, mode := range []policy.ApprovalMode{policy.ApprovalOff, policy.ApprovalLax, policy.ApprovalStrict} {
		must(t, WriteApprovalMode(state, mode))
		check(mode)
	}
	for _, text := range []string{"not json", `{"mode":"unknown"}`} {
		must(t, os.WriteFile(ApprovalModePath(state), []byte(text), 0o600))
		check(policy.ApprovalStrict)
	}
	must(t, os.WriteFile(ApprovalModePath(state), []byte(`{"mode":"lax"}`), 0o600))
	check(policy.ApprovalLax)
	must(t, os.Chmod(ApprovalModePath(state), 0o644))
	check(policy.ApprovalStrict)
}

func TestSettingsLockExcludesAndReleases(t *testing.T) {
	path := filepath.Join(t.TempDir(), "settings.json")
	first, second := NewSettingsStore(path), NewSettingsStore(path)
	lock, err := first.lock()
	must(t, err)
	// A duplicate shares the open file description, as an inherited
	// descriptor does before a forked child completes exec.
	inherited, err := syscall.Dup(int(lock.file.Fd()))
	must(t, err)
	defer func() { testutil.Check(t, syscall.Close(inherited)) }()
	update := protocol.SettingsUpdate{Changes: map[string]jsontext.Value{"interface.colors": jsontext.Value("false")}}
	if _, err := second.Load(); err == nil {
		t.Fatal("a reader passed a live lock")
	}
	if _, err := second.Apply(update); err == nil {
		t.Fatal("a writer passed a live lock")
	}
	lock.unlock()
	_, err = second.Apply(update)
	must(t, err)
	saved, err := second.Load()
	must(t, err)
	if saved.Revision != 1 {
		t.Fatal(saved.Revision)
	}
}

func TestViewExtendsOrAsksForRebuild(t *testing.T) {
	records := []jsontext.Value{
		jsontext.Value(`{"type":"message","message":{"role":"user","text":"question"}}`),
		jsontext.Value(`{"type":"message","message":{"role":"assistant","text":"answer"}}`),
	}
	view, err := buildHistoryView(records, nil)
	must(t, err)
	extend := func(want bool, record string) {
		t.Helper()
		records = append(records, jsontext.Value(record))
		if got := view.extend(records); got != want {
			t.Fatal(record, got)
		}
	}
	extend(true, `{"type":"pi_session","data":{"entries":[]}}`)
	extend(true, `{"type":"pi_session","malformed":true}`)
	if view.records != len(records) || len(view.messages) != 2 {
		t.Fatal(view.records, len(view.messages))
	}
	extend(true, `{"type":"message","message":{"role":"user","text":"next"}}`)
	extend(true, `{"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"call-1","name":"read","arguments":{}}]}}`)
	extend(true, `{"type":"tool_outcome","id":"call-1","message":{"role":"tool","text":"ok","tool_call_id":"call-1","is_error":false}}`)
	if len(view.messages) != 5 || len(view.pending) != 0 {
		t.Fatal(len(view.messages), view.pending)
	}
	extend(false, `{"type":"steering","prompt_id":1,"text":"more"}`)
	records = records[:len(records)-1]
	extend(false, `{"type":"context_checkpoint","through":1,"active_from":3,"summary":"old"}`)
}

func TestDelegationSessionAndLegacyEvent(t *testing.T) {
	for _, session := range []string{"vYOfoL4w", "mMJRozHM", "Kzx0R5cq", "abc-123_45"} {
		must(t, validateDelegationSession(session))
	}
	for _, session := range []string{"", "..", "a/b", "session id", strings.Repeat("x", 257)} {
		if validateDelegationSession(session) == nil {
			t.Error("accepted", session)
		}
	}
	event, ok := decodeDelegationEvent([]byte(`{"id":"agent-legacy","task":"work","started":1,"status":"failed","output":"","output_truncated":false,"error":"copy failed","workspace":null,"evidence":"legacy.json"}`))
	if !ok || !event.Isolated {
		t.Fatal(event, ok)
	}
	f := newDelegationFixture(t, 1, policy.ModeExec)
	if _, err := NewDelegate(f.pool).Execute(t.Context(), jsontext.Value(`{"action":"spawn","task":"work","isolated":"true"}`), nil); err == nil || len(f.pool.Status()) != 0 {
		t.Fatal("a text flag started a child", err)
	}
}

func TestAttachmentCacheEvictsOldestAndFoldersAreRechecked(t *testing.T) {
	config := promptFixture(t)
	cache := NewAttachmentCache()
	payload := make([]byte, 5<<20)
	copy(payload, "\x89PNG\r\n\x1a\n")
	load := func(name string, mark byte) string {
		t.Helper()
		if mark != 0 {
			payload[8] = mark
			must(t, os.WriteFile(filepath.Join(config.Workspace, name), payload, 0o600))
		}
		part, err := cache.Load(&config, "s", name)
		must(t, err)
		return part.Data
	}
	var first string
	for index := range 8 {
		data := load(fmt.Sprintf("image%d.png", index), byte(index+1))
		if index == 0 {
			first = data
		}
	}
	if cache.Len() == 0 || cache.Len() >= 8 {
		t.Fatal("nothing was evicted", cache.Len(), cache.BytesUsed())
	}
	if load("image0.png", 100) == first {
		t.Fatal("stale image")
	}

	sessions := config.SessionsDir()
	images := filepath.Join(sessions, "Sess0001", "images")
	old := time.Now().Add(-4 * 24 * time.Hour)
	add := func(name string, age bool) string {
		t.Helper()
		must(t, os.MkdirAll(images, 0o700))
		path := filepath.Join(images, name)
		must(t, os.WriteFile(path, []byte("\x89PNG\r\n\x1a\n"), 0o600))
		if age {
			must(t, os.Chtimes(path, old, old))
		}
		return path
	}
	prune := func(want int) {
		t.Helper()
		if got := PruneSessionImages(sessions); got != want {
			t.Fatal(got, want)
		}
	}
	add("a.png", false)
	prune(0)
	if _, err := os.Stat(filepath.Join(filepath.Dir(sessions), imageCleanupStampFile)); err != nil {
		t.Fatal(err)
	}
	must(t, os.Chtimes(filepath.Join(images, "a.png"), old, old))
	prune(1)
	added := add("b.png", true)
	prune(1)
	if _, err := os.Stat(added); !errors.Is(err, os.ErrNotExist) {
		t.Fatal(err)
	}
	recent := add("c.png", false)
	prune(0)
	prune(0)
	if _, err := os.Stat(recent); err != nil {
		t.Fatal(err)
	}
}

func TestSessionNamesRetryCollisions(t *testing.T) {
	for range 64 {
		name, err := randomSessionName()
		must(t, err)
		if len(name) != 8 || strings.Trim(name, nameAlphabet) != "" {
			t.Fatal(name)
		}
	}
	root := t.TempDir()
	first := "Ab3dE9xZ"
	path := filepath.Join(root, first+".jsonl")
	must(t, os.WriteFile(path, []byte("keep existing data"), 0o600))
	calls := 0
	name, session, err := createNamedSessionWith(root, func() (string, error) {
		calls++
		if calls == 1 {
			return first, nil
		}
		return "Qw7Rt2Yk", nil
	})
	must(t, err)
	must(t, session.Close())
	data, err := os.ReadFile(path)
	if name == first || calls != 2 || err != nil || string(data) != "keep existing data" {
		t.Fatal(name, calls, err)
	}
	same := func() (string, error) { return first, nil }
	for _, attempt := range []func() (string, *Session, error){
		func() (string, *Session, error) { return createNamedSessionWith(root, same) },
		func() (string, *Session, error) { return createNamedSessionWith(filepath.Join(root, "missing"), same) },
		func() (string, *Session, error) {
			return createNamedSessionWith(root, func() (string, error) { return "", errors.New("entropy unavailable") })
		},
	} {
		if _, _, err := attempt(); err == nil {
			t.Fatal("name accepted")
		}
	}
}
