package harness

import (
	"encoding/json/jsontext"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func newTestSession(t *testing.T, state, id, workspace string) (*Session, string) {
	t.Helper()
	directory := SessionsDir(state)
	if err := os.MkdirAll(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(directory, id+".jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	header, err := encodeHeader(map[string]any{"type": "session", "workspace": workspace})
	if err != nil {
		t.Fatal(err)
	}
	if err := session.Append(header); err != nil {
		t.Fatal(err)
	}
	return session, path
}

func encodeHeader(value any) (jsontext.Value, error) {
	data, err := jsonTextValue(value), error(nil)
	return data, err
}

func TestSessionRepairsTornLastRecord(t *testing.T) {
	state := t.TempDir()
	session, path := newTestSession(t, state, "tornsession", "/work")
	if err := session.Append(jsontext.Value(`{"type":"message","message":{"role":"user","text":"hello","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null}}`)); err != nil {
		t.Fatal(err)
	}
	size := fileSize(t, path)
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	appendBytes(t, path, []byte(`{"version":1,"id":3,"parent":2,"entry":{"type":"mess`))
	if _, err := OpenSessionComplete(path); err == nil || !strings.Contains(err.Error(), "incomplete final record") {
		t.Fatalf("complete open error = %v", err)
	}
	reopened, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	if fileSize(t, path) != size {
		t.Fatalf("torn bytes were not truncated")
	}
	if reopened.RecordCount() != 2 {
		t.Fatalf("record count = %d", reopened.RecordCount())
	}
	history, err := reopened.History()
	if err != nil || len(history) != 1 || history[0].Text != "hello" {
		t.Fatalf("history = %#v, %v", history, err)
	}
	if err := reopened.Append(jsontext.Value(`{"type":"mode","mode":"exec"}`)); err != nil {
		t.Fatal(err)
	}
	if reopened.RecordCount() != 3 {
		t.Fatalf("record count after append = %d", reopened.RecordCount())
	}
	if err := reopened.Close(); err != nil {
		t.Fatal(err)
	}
	records, err := ReadLiveRecords(state, "tornsession")
	if err != nil || len(records) != 3 {
		t.Fatalf("live records = %d, %v", len(records), err)
	}
}

func fileSize(t *testing.T, path string) int64 {
	t.Helper()
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	return info.Size()
}

func appendBytes(t *testing.T, path string, data []byte) {
	t.Helper()
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_APPEND, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	if _, err := file.Write(data); err != nil {
		t.Fatal(err)
	}
}

func TestSessionLocksOneWriterAcrossProcesses(t *testing.T) {
	if os.Getenv("SPORE_LOCK_HELPER") == "1" {
		path := os.Getenv("SPORE_LOCK_PATH")
		file, err := os.OpenFile(path, os.O_RDWR, 0)
		if err != nil {
			t.Fatal(err)
		}
		if err := tryLock(file); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(os.Getenv("SPORE_LOCK_READY"), []byte("ready"), 0o600); err != nil {
			t.Fatal(err)
		}
		buf := make([]byte, 1)
		_, _ = os.Stdin.Read(buf)
		testutil.Close(t, file)
		return
	}
	state := t.TempDir()
	session, path := newTestSession(t, state, "locked1", "/work")
	if _, err := OpenSession(path); err == nil {
		t.Fatal("a second writer opened a locked journal")
	}
	idle, err := OpenIdleJournal(path)
	if err != nil || idle != nil {
		t.Fatalf("idle open = %#v, %v", idle, err)
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	ready := filepath.Join(t.TempDir(), "ready")
	command := exec.Command(os.Args[0], "-test.run=^TestSessionLocksOneWriterAcrossProcesses$")
	command.Env = append(os.Environ(), "SPORE_LOCK_HELPER=1", "SPORE_LOCK_PATH="+path, "SPORE_LOCK_READY="+ready)
	stdin, err := command.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(5 * time.Second)
	for {
		if _, err := os.Stat(ready); err == nil {
			break
		}
		if time.Now().After(deadline) {
			_ = command.Process.Kill()
			t.Fatal("lock helper did not start")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if _, err := OpenSession(path); err == nil {
		t.Fatal("a writer opened a journal held by another process")
	}
	if idle, err := OpenIdleJournal(path); err != nil || idle != nil {
		t.Fatalf("idle open while another process holds the journal = %#v, %v", idle, err)
	}
	testutil.Close(t, stdin)
	if err := command.Wait(); err != nil {
		t.Fatal(err)
	}
	reopened, err := OpenSession(path)
	if err != nil {
		t.Fatalf("open after lock release: %v", err)
	}
	testutil.Close(t, reopened)
}

func TestSessionModesAndSymlinks(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := EnsureLayout(state); err != nil {
		t.Fatal(err)
	}
	if info, err := os.Stat(state); err != nil || info.Mode().Perm() != 0o700 {
		t.Fatalf("state mode = %v, %v", info, err)
	}
	if info, err := os.Stat(SessionsDir(state)); err != nil || info.Mode().Perm() != 0o700 {
		t.Fatalf("sessions mode = %v, %v", info, err)
	}
	session, path := newTestSession(t, state, "modesession", "/work")
	if info, err := os.Stat(path); err != nil || info.Mode().Perm() != 0o600 {
		t.Fatalf("journal mode = %v, %v", info, err)
	}
	testutil.Close(t, session)
	link := filepath.Join(SessionsDir(state), "link.jsonl")
	if err := os.Symlink(path, link); err != nil {
		t.Fatal(err)
	}
	if _, err := OpenSession(link); err == nil {
		t.Fatal("symlinked journal opened")
	}
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := OpenSession(path); err == nil || !strings.Contains(err.Error(), "owner-only") {
		t.Fatalf("shared journal error = %v", err)
	}
	if err := os.Chmod(state, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := EnsureLayout(state); err == nil || !strings.Contains(err.Error(), "owner-only") {
		t.Fatalf("state mode error = %v", err)
	}
}

func TestLargeJournalStreams(t *testing.T) {
	state := t.TempDir()
	session, path := newTestSession(t, state, "largesession", "/work")
	payload := strings.Repeat("x", 9000)
	for index := 0; index < 2400; index++ {
		if err := session.Append(jsonTextValue(map[string]any{
			"type":  "message",
			"pad":   payload,
			"index": index,
		})); err != nil {
			t.Fatal(err)
		}
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	if info, err := os.Stat(path); err != nil || info.Size() < int64(minJournalBytes) {
		t.Fatalf("large journal size = %v, %v", info, err)
	}
	records, err := ReadLiveRecords(state, "largesession")
	if err != nil {
		t.Fatal(err)
	}
	if len(records) != 2401 {
		t.Fatalf("record count = %d", len(records))
	}
	reopened, err := OpenSessionComplete(path)
	if err != nil {
		t.Fatal(err)
	}
	if reopened.RecordCount() != 2401 {
		t.Fatalf("complete record count = %d", reopened.RecordCount())
	}
	testutil.Close(t, reopened)
}

func TestUnknownRecordsSurviveRewriteAndHandleAppends(t *testing.T) {
	state := t.TempDir()
	session, path := newTestSession(t, state, "unknown1", "/work")
	defer testutil.Close(t, session)
	if err := session.Append(jsontext.Value(`{"type":"message","message":{"role":"user","text":"question","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null}}`)); err != nil {
		t.Fatal(err)
	}
	unknown := jsontext.Value(`{"type":"future_record","payload":{"kept":true}}`)
	if err := session.Append(unknown); err != nil {
		t.Fatal(err)
	}
	handle := session.Handle()
	if err := handle.Append(jsontext.Value(`{"type":"mode","mode":"plan"}`)); err != nil {
		t.Fatal(err)
	}
	if err := session.Append(jsontext.Value(`{"type":"yolo","enabled":false}`)); err != nil {
		t.Fatal(err)
	}
	records, err := ReadLiveRecords(state, "unknown1")
	if err != nil {
		t.Fatal(err)
	}
	if len(records) != 5 {
		t.Fatalf("records = %d", len(records))
	}
	if string(records[2]) != string(unknown) {
		t.Fatalf("unknown record changed: %s", records[2])
	}
	replacement := rolloverRecords(records)
	if len(replacement) != len(records) {
		t.Fatalf("rollover length changed")
	}
	if string(replacement[2]) != string(unknown) {
		t.Fatalf("unknown record did not survive rollover: %s", replacement[2])
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := OpenSessionComplete(path)
	if err != nil {
		t.Fatal(err)
	}
	if reopened.RecordCount() != 5 {
		t.Fatalf("reopened count = %d", reopened.RecordCount())
	}
	testutil.Close(t, reopened)
}

func TestReconcileAndRecovery(t *testing.T) {
	state := t.TempDir()
	session, _ := newTestSession(t, state, "recovers1", "/work")
	if err := session.Append(jsontext.Value(`{"type":"message","message":{"role":"user","text":"go","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null}}`)); err != nil {
		t.Fatal(err)
	}
	call := jsontext.Value(`{"type":"message","prompt_id":2,"message":{"role":"assistant","text":"","tool_calls":[{"id":"call1","name":"bash","arguments":{"command":"touch x"}}],"tool_call_id":null,"is_error":false,"provider_data":null}}`)
	if err := session.Append(call); err != nil {
		t.Fatal(err)
	}
	if err := session.RequireCompleteCalls(); err == nil || !strings.Contains(err.Error(), "incomplete tool calls") {
		t.Fatalf("pending error = %v", err)
	}
	uncertain, err := InspectReconciliation(session.Records())
	if err != nil || len(uncertain) != 1 || uncertain[0].ToolID != "call1" {
		t.Fatalf("uncertain = %#v, %v", uncertain, err)
	}
	evidencePath := filepath.Join(t.TempDir(), "evidence.txt")
	if err := os.WriteFile(evidencePath, []byte("checked workspace"), 0o600); err != nil {
		t.Fatal(err)
	}
	evidence, err := ReadEvidence(evidencePath)
	if err != nil || evidence != "checked workspace" {
		t.Fatalf("evidence = %q, %v", evidence, err)
	}
	if err := Reconcile(session, 2, "call1", DecisionNotRun, evidence); err != nil {
		t.Fatal(err)
	}
	if err := Reconcile(session, 2, "call1", DecisionNotRun, evidence); err != nil {
		t.Fatalf("second reconcile is not idempotent: %v", err)
	}
	if err := session.RequireCompleteCalls(); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, session)
}

func TestUsageHistoryRoundTrip(t *testing.T) {
	state := t.TempDir()
	history := NewUsageHistory(state)
	account := "acct"
	if err := history.Record(100, "openai", &account, 10, 20); err != nil {
		t.Fatal(err)
	}
	summary := history.Summary("openai", &account, 200)
	if summary.SevenDays.InputTokens != 10 || summary.SevenDays.OutputTokens != 20 {
		t.Fatalf("summary = %+v", summary)
	}
	if err := os.Chmod(filepath.Join(state, "usage-history.json"), 0o644); err != nil && !errors.Is(err, os.ErrNotExist) {
		t.Fatal(err)
	}
}

func TestSessionRustHelperInterop(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_SESSION_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_SESSION_HELPER to run cross-language session checks")
	}
	state := t.TempDir()
	if err := os.Chmod(state, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := EnsureLayout(state); err != nil {
		t.Fatal(err)
	}
	rustPath := filepath.Join(state, "sessions", "rust1.jsonl")
	output, err := exec.Command(helper, "create", rustPath).CombinedOutput()
	if err != nil || strings.TrimSpace(string(output)) != "created" {
		t.Fatalf("rust create = %q, %v", output, err)
	}
	session, err := OpenSessionComplete(rustPath)
	if err != nil {
		t.Fatalf("go open of rust journal: %v", err)
	}
	if session.RecordCount() != 2 {
		t.Fatalf("records = %d", session.RecordCount())
	}
	history, err := session.History()
	if err != nil || len(history) != 1 || history[0].Role != "user" || history[0].Text != "from rust" {
		t.Fatalf("history = %+v, %v", history, err)
	}
	testutil.Close(t, session)

	goSession, goPath := newTestSession(t, state, "go1", "/work")
	if err := goSession.Append(jsontext.Value(`{"type":"message","message":{"role":"user","text":"from go","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null}}`)); err != nil {
		t.Fatal(err)
	}
	if err := goSession.Close(); err != nil {
		t.Fatal(err)
	}
	output, err = exec.Command(helper, "inspect", goPath).CombinedOutput()
	if err != nil || !strings.HasPrefix(string(output), "2\n") || !strings.Contains(string(output), "from go") {
		t.Fatalf("rust inspect = %q, %v", output, err)
	}

	holding := exec.Command(helper, "hold", rustPath)
	stdin, err := holding.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := holding.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := holding.Start(); err != nil {
		t.Fatal(err)
	}
	line := make([]byte, 7)
	if _, err := io.ReadFull(stdout, line); err != nil || string(line) != "locked\n" {
		t.Fatalf("rust hold = %q, %v", line, err)
	}
	if _, err := OpenSession(rustPath); err == nil {
		t.Fatal("Go opened a journal locked by Rust")
	}
	if idle, err := OpenIdleJournal(rustPath); err != nil || idle != nil {
		t.Fatalf("Go idle open while Rust locked = %#v, %v", idle, err)
	}
	testutil.Close(t, stdin)
	if err := holding.Wait(); err != nil {
		t.Fatal(err)
	}
	opened, err := OpenSession(rustPath)
	if err != nil {
		t.Fatalf("Go open after Rust release: %v", err)
	}
	try := exec.Command(helper, "try", rustPath)
	if err := try.Run(); err == nil {
		t.Fatal("Rust opened a journal locked by Go")
	}
	testutil.Close(t, opened)
}
