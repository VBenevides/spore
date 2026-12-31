package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/testutil"
)

func pageUser(text string) jsontext.Value {
	data, _ := json.Marshal(map[string]any{"type": "message", "message": map[string]any{"role": "user", "text": text}})
	return data
}

func pageAssistant(text string) jsontext.Value {
	data, _ := json.Marshal(map[string]any{"type": "message", "message": map[string]any{"role": "assistant", "text": text, "tool_calls": []any{}}})
	return data
}

func pageExchange(prompt, reply string) []jsontext.Value {
	data, _ := json.Marshal(map[string]any{"type": "btw_message", "prompt": prompt, "reply": reply})
	return []jsontext.Value{data}
}

func TestPagesDetachedExchangeRules(t *testing.T) {
	records := append([]jsontext.Value{pageUser("main question"), pageAssistant("main answer")},
		pageExchange("side q1", "side a1")...)
	records = append(records, pageExchange("side q2", "side a2")...)
	records = append(records, pageExchange("side q3", "side a3")...)
	if bounds := PageBounds(records); !reflect.DeepEqual(bounds, []pageSpan{{0, 2, false}, {2, 5, true}}) {
		t.Fatalf("bounds = %+v", bounds)
	}
	pages := IndexPages(records)
	if len(pages) != 2 || pages[0].Index != 0 || pages[0].Detached || pages[1].Index != 1 || !pages[1].Detached || pages[1].PromptID != 3 {
		t.Fatalf("pages = %+v", pages)
	}
	records = append(records, pageUser("follow up"))
	if bounds := PageBounds(records); !reflect.DeepEqual(bounds, []pageSpan{{0, 2, false}, {2, 5, true}, {5, 6, false}}) {
		t.Fatalf("bounds = %+v", bounds)
	}
}

func TestPagesWithdrawalAndContinuation(t *testing.T) {
	records := []jsontext.Value{
		pageUser("first"), pageAssistant("answer"), pageUser("forget me"),
		jsontext.Value(`{"type":"interaction_timing","prompt_id":3,"elapsed_ms":2000,"status":"cancelled"}`),
		jsontext.Value(`{"type":"prompt_withdrawn","prompt_id":3}`),
	}
	if err := ValidateMetadata(records); err != nil {
		t.Fatal(err)
	}
	if bounds := PageBounds(records); !reflect.DeepEqual(bounds, []pageSpan{{0, 2, false}}) {
		t.Fatalf("bounds = %+v", bounds)
	}
	restored, err := Restore(records)
	if err != nil || len(restored) != 2 || restored[0].Text != "first" {
		t.Fatalf("restored=%+v err=%v", restored, err)
	}
	for _, effect := range []jsontext.Value{
		pageAssistant("reply"),
		jsontext.Value(`{"type":"output_text","text":"partial reply"}`),
		jsontext.Value(`{"type":"reasoning","text":"partial thought"}`),
		jsontext.Value(`{"type":"tool_intent","id":"call","name":"read"}`),
		jsontext.Value(`{"type":"exec_intent","id":"shell","command":"true"}`),
	} {
		withdrawn := []jsontext.Value{pageUser("forget me"), effect, jsontext.Value(`{"type":"prompt_withdrawn","prompt_id":1}`)}
		if CanWithdrawPrompt(withdrawn, 1, 2) {
			t.Fatalf("withdrawal hid effect %s", effect)
		}
		if _, err := Restore(withdrawn); err == nil {
			t.Fatalf("restore accepted withdrawal hiding %s", effect)
		}
	}
	for _, text := range []string{"Continue the interrupted task", "Continue the interrupted work"} {
		records := []jsontext.Value{pageUser("current task"), pageUser(text), pageAssistant("done")}
		restored, err := Restore(records)
		if err != nil || len(restored) != 3 || restored[1].Role != "user" || restored[1].Text != text {
			t.Fatalf("restored=%+v err=%v", restored, err)
		}
	}
	records = []jsontext.Value{
		pageUser("current task"),
		jsontext.Value(`{"type":"continuation","text":"Continue the interrupted work"}`),
		pageAssistant("done"),
		jsontext.Value(`{"type":"interaction_timing","prompt_id":1,"elapsed_ms":4000,"status":"completed"}`),
	}
	if bounds := PageBounds(records); !reflect.DeepEqual(bounds, []pageSpan{{0, 4, false}}) {
		t.Fatalf("continuation bounds = %+v", bounds)
	}
	restored, err = Restore(records)
	if err != nil || len(restored) != 3 || restored[1].Text != "Continue the interrupted work" {
		t.Fatalf("continuation restore=%+v err=%v", restored, err)
	}
	if elapsed, ok, err := ElapsedMS(records, 1); err != nil || !ok || elapsed != 4000 {
		t.Fatalf("elapsed=%d ok=%v err=%v", elapsed, ok, err)
	}
}

func TestPagesLateTimingAndCheckpointContinuation(t *testing.T) {
	records := []jsontext.Value{
		pageUser("fix the bug"),
		pageUser("Continue the interrupted work"),
		pageAssistant("fixed"),
		jsontext.Value(`{"type":"interaction_timing","prompt_id":1,"elapsed_ms":509743,"status":"completed"}`),
	}
	if err := ValidateMetadata(records); err != nil {
		t.Fatal(err)
	}
	if len(IndexPages(records)) != 2 {
		t.Fatal("late timing page count")
	}
	if elapsed, ok, err := ElapsedMS(records, 1); err != nil || !ok || elapsed != 509743 {
		t.Fatalf("elapsed=%d ok=%v err=%v", elapsed, ok, err)
	}
	if _, ok, err := ElapsedMS(records, 2); err != nil || ok {
		t.Fatalf("second page elapsed ok=%v err=%v", ok, err)
	}
	duplicate := append(append([]jsontext.Value{}, records...), jsontext.Value(`{"type":"interaction_timing","prompt_id":1,"elapsed_ms":1,"status":"completed"}`))
	if _, _, err := ElapsedMS(duplicate, 1); err == nil {
		t.Fatal("duplicate timing accepted")
	}
	future := append(append([]jsontext.Value{}, records...), jsontext.Value(`{"type":"interaction_timing","prompt_id":9,"elapsed_ms":1,"status":"completed"}`))
	if _, _, err := ElapsedMS(future, 1); err == nil {
		t.Fatal("future timing accepted")
	}
	checkpoint := []jsontext.Value{
		jsontext.Value(`{"type":"session","page_context_version":1}`),
		jsontext.Value(`{"type":"continuation","text":"Continue the interrupted work"}`),
		pageAssistant("more work"),
		jsontext.Value(`{"type":"context_checkpoint","through":0,"active_from":2,"summary":"Earlier work","preserved_users":[]}`),
	}
	if err := ValidateMetadata(checkpoint); err != nil {
		t.Fatal(err)
	}
	restored, err := Restore(checkpoint)
	if err != nil || len(restored) != 3 || restored[0].Role != "assistant" || restored[1].Text != "Continue the interrupted work" {
		t.Fatalf("restored=%+v err=%v", restored, err)
	}
}

func writeCheckpointFixture(t *testing.T, path string, archived, active, filler int) {
	t.Helper()
	text := strings.Repeat("x", filler)
	var body strings.Builder
	id := 0
	appendEntry := func(entry map[string]any) {
		id++
		var parent any = id - 1
		if id == 1 {
			parent = nil
		}
		data, err := json.Marshal(map[string]any{"version": 1, "id": id, "parent": parent, "entry": entry})
		if err != nil {
			t.Fatal(err)
		}
		body.Write(data)
		body.WriteByte('\n')
	}
	for index := 0; index < archived/3; index++ {
		appendEntry(map[string]any{"type": "message", "message": map[string]any{"role": "user", "text": fmt.Sprintf("ask %d %s", index, text)}})
		appendEntry(map[string]any{"type": "message", "message": map[string]any{
			"role":       "assistant",
			"text":       fmt.Sprintf("turn %d %s", index, text),
			"tool_calls": []any{map[string]any{"id": fmt.Sprintf("call-%d", index), "name": "read", "arguments": "{}"}},
		}})
		appendEntry(map[string]any{"type": "tool_outcome", "id": fmt.Sprintf("call-%d", index), "message": map[string]any{
			"role": "tool", "tool_call_id": fmt.Sprintf("call-%d", index), "text": fmt.Sprintf("out %d %s", index, text),
		}})
	}
	var prompts []uint64
	position := 0
	for _, line := range strings.Split(strings.TrimSuffix(body.String(), "\n"), "\n") {
		position++
		var record struct {
			Entry struct {
				Type    string `json:"type"`
				Message struct {
					Role string `json:"role"`
				} `json:"message"`
			} `json:"entry"`
		}
		if err := json.Unmarshal([]byte(line), &record); err != nil {
			t.Fatal(err)
		}
		if record.Entry.Type == "message" && record.Entry.Message.Role == "user" {
			prompts = append(prompts, uint64(position))
		}
	}
	activeFrom := prompts[len(prompts)-1]
	through := prompts[len(prompts)-2]
	appendEntry(map[string]any{"type": "context_checkpoint", "through": through, "active_from": activeFrom, "summary": "archived summary " + text})
	for index := 0; index < active; index++ {
		role := "user"
		if index%2 == 1 {
			role = "assistant"
		}
		appendEntry(map[string]any{"type": "message", "message": map[string]any{"role": role, "text": fmt.Sprintf("live %d %s", index, text)}})
	}
	if err := os.WriteFile(path, []byte(body.String()), 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestActiveSessionUsesLiteArchive(t *testing.T) {
	directory := t.TempDir()
	if err := os.Chmod(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(directory, "Tail0001.jsonl")
	copyPath := filepath.Join(directory, "Tail0001-full.jsonl")
	// About 5 MiB: 6,000 archived records and 100 live records of 512 bytes.
	writeCheckpointFixture(t, path, 6000, 100, 512)
	data, err := os.ReadFile(path)
	if err != nil || len(data) < minJournalBytes {
		t.Fatalf("fixture size = %d err=%v", len(data), err)
	}
	if err := os.WriteFile(copyPath, data, 0o600); err != nil {
		t.Fatal(err)
	}

	runtime.GC()
	var before runtime.MemStats
	runtime.ReadMemStats(&before)
	full, err := OpenSession(copyPath)
	if err != nil {
		t.Fatal(err)
	}
	runtime.GC()
	var afterFull runtime.MemStats
	runtime.ReadMemStats(&afterFull)
	fullBytes := afterFull.HeapAlloc - before.HeapAlloc
	fullRecords := full.Records()
	if full.Archive() != nil {
		t.Fatal("full load used archive")
	}
	fullCount := len(fullRecords)
	fullPages := IndexPages(fullRecords)
	fullRestored, err := Restore(fullRecords)
	if err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, full)
	runtime.GC()

	runtime.GC()
	var beforeLite runtime.MemStats
	runtime.ReadMemStats(&beforeLite)
	lite, err := OpenSessionActive(path)
	if err != nil {
		t.Fatal(err)
	}
	runtime.GC()
	var afterLite runtime.MemStats
	runtime.ReadMemStats(&afterLite)
	liteBytes := afterLite.HeapAlloc - beforeLite.HeapAlloc
	if lite.Archive() == nil {
		t.Fatal("lite load has no archive reader")
	}
	if lite.RecordCount() != fullCount {
		t.Fatalf("lite records = %d full = %d", lite.RecordCount(), fullCount)
	}
	stubbed := false
	for _, record := range lite.Records() {
		if agent.IsArchived(record) {
			stubbed = true
			break
		}
	}
	if !stubbed {
		t.Fatal("lite load kept no archived stubs")
	}
	litePages := IndexPages(lite.Records())
	if !reflect.DeepEqual(litePages, fullPages) {
		t.Fatalf("lite pages differ from full pages")
	}
	liteRestored, err := Restore(lite.Records())
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(liteRestored, fullRestored) {
		t.Fatal("lite restore differs from full restore")
	}
	if liteBytes >= fullBytes {
		t.Fatalf("lite kept %d bytes, full kept %d bytes", liteBytes, fullBytes)
	}
	testutil.Close(t, lite)
}

func TestActiveSessionWithoutCheckpointHasNoArchive(t *testing.T) {
	state := t.TempDir()
	session, path := newTestSession(t, state, "nocheckpoint", "/work")
	payload := strings.Repeat("x", 2048)
	for index := 0; index < 600; index++ {
		if err := session.Append(pageUser(fmt.Sprintf("prompt %d %s", index, payload))); err != nil {
			t.Fatal(err)
		}
	}
	testutil.Close(t, session)
	lite, err := OpenSessionActive(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, lite)
	if lite.Archive() != nil || lite.RecordCount() != 601 {
		t.Fatalf("archive=%v records=%d", lite.Archive() != nil, lite.RecordCount())
	}
}
