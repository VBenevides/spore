package server

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// archivedJournal writes 60 interactions with large tool results, then a
// checkpoint that archives them.
func archivedJournal(t *testing.T, root, id string) string {
	t.Helper()
	sessions := harness.SessionsDir(root + "/state")
	if err := os.MkdirAll(sessions, 0o700); err != nil {
		t.Fatal(err)
	}
	path := sessions + "/" + id + ".jsonl"
	session, err := harness.CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	appendRecord := func(record string) {
		t.Helper()
		if err := session.Append([]byte(record)); err != nil {
			t.Fatal(err)
		}
	}
	appendRecord(fmt.Sprintf(`{"type":"session","workspace":%q,"page_context_version":1}`, root))
	filler := strings.Repeat("o", 32*1024)
	for index := range 60 {
		prompt := session.RecordCount() + 1
		appendRecord(fmt.Sprintf(`{"type":"message","message":{"role":"user","text":"question %d"}}`, index))
		appendRecord(fmt.Sprintf(`{"type":"message","message":{"role":"assistant","text":"working","tool_calls":[{"id":"call%d","name":"bash","arguments":{"command":"echo %d"}}]}}`, index, index))
		appendRecord(fmt.Sprintf(`{"type":"tool_intent","id":"call%d","name":"bash","arguments":{"command":"echo %d"}}`, index, index))
		appendRecord(fmt.Sprintf(`{"type":"tool_outcome","id":"call%d","message":{"role":"tool","tool_call_id":"call%d","text":"RESULT-%d %s"}}`, index, index, index, filler))
		appendRecord(fmt.Sprintf(`{"type":"message","message":{"role":"assistant","text":"answer %d"}}`, index))
		appendRecord(fmt.Sprintf(`{"type":"interaction_timing","prompt_id":%d,"elapsed_ms":5,"status":"completed"}`, prompt))
	}
	history, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	next := []models.Message{models.AssistantText("Summary of the early work")}
	for _, message := range history {
		if message.Role == "user" {
			next = append(next, message)
		}
	}
	next = append(next, history[len(history)-1])
	checkpoint, err := agent.CheckpointTransition(session.Records(), history, next)
	if err != nil || checkpoint == nil {
		t.Fatal(checkpoint, err)
	}
	data, err := json.Marshal(map[string]any{"type": "context_checkpoint", "through": checkpoint.Through,
		"active_from": checkpoint.ActiveFrom, "summary": checkpoint.Summary, "preserved_users": checkpoint.PreservedUsers})
	if err != nil {
		t.Fatal(err)
	}
	appendRecord(string(data))
	appendRecord(`{"type":"message","message":{"role":"user","text":"live question"}}`)
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestArchivedPageShowsItsOriginalText(t *testing.T) {
	root := t.TempDir()
	path := archivedJournal(t, root, "Arch0001")
	info, err := os.Stat(path)
	if err != nil || info.Size() <= 1024*1024 {
		t.Fatal(info, err)
	}
	input, output := resumedServer(t, root, "Arch0001")
	read := func(id string, offset uint) map[string]any {
		t.Helper()
		return result(t, call(t, input, output, id, protocol.ReadInteractionCommand{Index: new(uint(5)), Offset: offset}))
	}
	page := read("page", 0)
	text, _ := page["text"].(string)
	for _, want := range []string{"question 5", "RESULT-5 ", "echo 5"} {
		if !strings.Contains(text, want) {
			t.Fatal("missing", want, len(text))
		}
	}
	next, ok := page["next_offset"].(float64)
	if page["archived"] != true || !ok {
		t.Fatal(page["archived"], page["next_offset"])
	}
	if text, _ := read("more", uint(next))["text"].(string); !strings.Contains(text, "answer 5") {
		t.Fatal("the archived answer lost its text")
	}
}

func TestFiftyArchivedReadsLeaveTheHeapFlat(t *testing.T) {
	root := t.TempDir()
	archivedJournal(t, root, "Arch0001")
	input, output := resumedServer(t, root, "Arch0001")
	readPage(t, input, output, "warm", 1)
	readPage(t, input, output, "warm2", 1)
	baseline := heapInUse()
	for index := range 50 {
		readPage(t, input, output, fmt.Sprintf("r%d", index), uint(1+index%5))
	}
	// The journal is about 2 MB. A retained copy per read would grow by that
	// much fifty times over.
	if growth := heapInUse() - baseline; growth >= 4<<20 {
		t.Fatal("fifty archived reads kept", growth, "bytes")
	}
}
