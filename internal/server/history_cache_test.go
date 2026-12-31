package server

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

// writeJournal saves a session with the given prompts, each with a reply.
func writeJournal(t *testing.T, root, id string, prompts []string) string {
	t.Helper()
	sessions := harness.SessionsDir(filepath.Join(root, "state"))
	if err := os.MkdirAll(sessions, 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(sessions, id+".jsonl")
	session, err := harness.CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	records := []string{fmt.Sprintf(`{"type":"session","workspace":%q,"page_context_version":1}`, root)}
	for _, prompt := range prompts {
		records = append(records, fmt.Sprintf(`{"type":"message","message":{"role":"user","text":%q}}`, prompt),
			`{"type":"message","message":{"role":"assistant","text":"ack"}}`)
	}
	for _, record := range records {
		if err := session.Append([]byte(record)); err != nil {
			t.Fatal(err)
		}
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	return path
}

// resumedServer serves a saved session. Its only reply stays pending.
func resumedServer(t *testing.T, root, id string) (io.WriteCloser, *bufio.Reader) {
	t.Helper()
	script := filepath.Join(root, "script.json")
	step := `[{"reply":{"text":"done","tool_calls":[],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"stop"},"delay_ms":30000}]`
	if err := os.WriteFile(script, []byte(step), 0o600); err != nil {
		t.Fatal(err)
	}
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir = root, filepath.Join(root, "state")
	config.Backend, config.Script = "none", &script
	app, err := openTestApplication(config, &id)
	if err != nil {
		t.Fatal(err)
	}
	_, input, output, _ := serveApplication(t, app.(*harness.Application))
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	return input, output
}

func heapInUse() int64 {
	runtime.GC()
	runtime.GC()
	var stats runtime.MemStats
	runtime.ReadMemStats(&stats)
	return int64(stats.HeapAlloc)
}

func readPage(t *testing.T, input io.Writer, output *bufio.Reader, id string, index uint) string {
	t.Helper()
	page := result(t, call(t, input, output, id, protocol.ReadInteractionCommand{Index: &index}))
	text, _ := page["text"].(string)
	return text
}

func TestRunningTurnKeepsNoSecondRecordCopy(t *testing.T) {
	root := t.TempDir()
	prompts := make([]string, 300)
	for i := range prompts {
		prompts[i] = fmt.Sprint(i, " ", strings.Repeat("q", 40*1024))
	}
	info, err := os.Stat(writeJournal(t, root, "Dup00001", prompts))
	if err != nil || info.Size() < 8<<20 {
		t.Fatal(info, err)
	}
	input, output := resumedServer(t, root, "Dup00001")
	result(t, call(t, input, output, "start", protocol.PromptCommand{Text: "go"}))
	nextEvent(t, output, "page_state")
	read := func(index uint) {
		t.Helper()
		if text := readPage(t, input, output, fmt.Sprint("page", index), index); !strings.Contains(text, "qqqq") {
			t.Fatal("the display read lost its text", text)
		}
	}
	// The turn builds its provider request while the first read runs.
	read(1)
	time.Sleep(time.Second)
	read(2)
	baseline := heapInUse()
	for index := uint(3); index < 14; index += 2 {
		read(index)
	}
	// A retained record copy would hold the whole journal.
	if retained := heapInUse() - baseline; retained >= 2<<20 {
		t.Fatal("display reads kept bytes:", retained)
	}
}

func TestRecordAppendedDuringATurnIsRead(t *testing.T) {
	root := t.TempDir()
	journal := writeJournal(t, root, "Live0001", []string{"one", "two"})
	input, output := resumedServer(t, root, "Live0001")
	result(t, call(t, input, output, "start", protocol.PromptCommand{Text: "go"}))
	nextEvent(t, output, "page_state")
	data, err := os.ReadFile(journal)
	if err != nil {
		t.Fatal(err)
	}
	next := strings.Count(string(data), "\n") + 1
	file, err := os.OpenFile(journal, os.O_APPEND|os.O_WRONLY, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	// The turn holds the journal, so write the bytes it would add.
	_, err = fmt.Fprintf(file, `{"version":1,"id":%d,"parent":%d,"entry":{"type":"message","message":{"role":"user","text":"while the turn runs"}}}`+"\n", next, next-1)
	testutil.Check(t, err)
	if text := readPage(t, input, output, "page", 3); !strings.Contains(text, "while the turn runs") {
		t.Fatal(text)
	}
}

func TestEmptyJournalAnswersAPageRead(t *testing.T) {
	input, output := startedServer(t, `[]`)
	reply := call(t, input, output, "page", protocol.ReadInteractionCommand{})
	failure, _ := reply["error"].(map[string]any)
	if message, _ := failure["message"].(string); !strings.Contains(message, "no interactions") {
		t.Fatal(reply)
	}
}

func TestSessionSwitchLeavesNoOldPage(t *testing.T) {
	root := t.TempDir()
	writeJournal(t, root, "Old00001", []string{"OLD-MARKER prompt"})
	writeJournal(t, root, "New00002", []string{"NEW-MARKER prompt"})
	input, output := resumedServer(t, root, "Old00001")
	if text := readPage(t, input, output, "old", 0); !strings.Contains(text, "OLD-MARKER") {
		t.Fatal(text)
	}
	result(t, call(t, input, output, "switch", protocol.ResumeCommand{Session: "New00002"}))
	text := readPage(t, input, output, "new", 0)
	if !strings.Contains(text, "NEW-MARKER") || strings.Contains(text, "OLD-MARKER") {
		t.Fatal(text)
	}
	tree := result(t, call(t, input, output, "tree", protocol.SessionTreeCommand{Session: "New00002"}))
	if strings.Contains(fmt.Sprint(tree), "OLD-MARKER") {
		t.Fatal(tree)
	}
}

// An idle application lends its records, so a read keeps no second copy.
func TestOnePageReadKeepsNoSecondRecordList(t *testing.T) {
	root := t.TempDir()
	prompts := make([]string, 300)
	for i := range prompts {
		prompts[i] = fmt.Sprint(i, " ", strings.Repeat("x", 32*1024))
	}
	info, err := os.Stat(writeJournal(t, root, "Page0001", prompts))
	if err != nil || info.Size() < 8<<20 {
		t.Fatal(info, err)
	}
	input, output := resumedServer(t, root, "Page0001")
	baseline := heapInUse()
	text := readPage(t, input, output, "page", 299)
	retained := int64(heapInUse()) - int64(baseline)
	if !strings.Contains(text, "xxxx") {
		t.Fatal(text)
	}
	if retained >= 2<<20 {
		t.Fatal("one page read kept bytes:", retained)
	}
}
