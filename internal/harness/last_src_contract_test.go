package harness

import (
	"context"
	"encoding/json/jsontext"
	"math"
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func TestSessionSummaryFollowsEveryRecord(t *testing.T) {
	const max = uint64(math.MaxUint64)
	rows := []struct {
		record string
		totals [4]uint64
		tokens uint64
		known  bool
		guess  bool
	}{
		{record: `{"type":"message","message":{"role":"user","text":"prompt"}}`},
		{`{"type":"usage","usage":{"input_tokens":17,"output_tokens":4,"cache_read_tokens":5,"cache_write_tokens":2}}`, [4]uint64{17, 4, 5, 2}, 24, true, false},
		{`{"type":"usage","source":"compaction","usage":{"input_tokens":999}}`, [4]uint64{17, 4, 5, 2}, 24, true, false},
		{`{"type":"context_checkpoint","context_tokens":100}`, [4]uint64{17, 4, 5, 2}, 100, true, true},
		{`{"type":"pi_session","context_tokens":42}`, [4]uint64{17, 4, 5, 2}, 42, true, true},
		{`{"type":"usage","usage":{"input_tokens":0}}`, [4]uint64{17, 4, 5, 2}, 42, true, true},
		{`{"type":"usage","usage":{"input_tokens":13}}`, [4]uint64{30, 4, 5, 2}, 13, true, false},
		{`{"type":"context_checkpoint_reset"}`, [4]uint64{30, 4, 5, 2}, 0, false, false},
		{`{"type":"context_checkpoint"}`, [4]uint64{30, 4, 5, 2}, 0, false, false},
		{`{"type":"usage","usage":{"input_tokens":18446744073709551615,"cache_read_tokens":5}}`, [4]uint64{max, 4, 10, 2}, max, true, false},
	}
	var summary sessionSummary
	for index, row := range rows {
		summary.observe(jsontext.Value(row.record))
		input, output, read, write := summary.usageTotals()
		tokens, estimated, known := summary.lastContextSize()
		if [4]uint64{input, output, read, write} != row.totals || tokens != row.tokens || estimated != row.guess || known != row.known {
			t.Fatal(index, input, output, read, write, tokens, estimated, known)
		}
	}
}

func TestReconciliationSurvivesALaterPrompt(t *testing.T) {
	proposal := models.AssistantText("")
	proposal.ToolCalls = []models.ToolCall{{ID: "pending", Name: "bash", Arguments: jsontext.Value(`{}`)}}
	records := []jsontext.Value{
		mustJSON(map[string]any{"type": "message", "message": models.UserMessage("first")}),
		mustJSON(map[string]any{"type": "message", "message": proposal}),
		jsontext.Value(`{"type":"tool_intent","id":"pending","name":"bash"}`),
		mustJSON(map[string]any{"type": "message", "message": models.UserMessage("second")}),
	}
	calls, err := InspectReconciliation(records)
	if err != nil || len(calls) != 1 || calls[0].PromptID != 1 || !calls[0].IntentSaved {
		t.Fatal(calls, err)
	}
	records = append(records, jsontext.Value(`{"type":"tool_reconciliation","prompt_id":1,"tool_id":"pending","decision":"completed","evidence":"User verified the effect"}`))
	if calls, err := InspectReconciliation(records); err != nil || len(calls) != 0 {
		t.Fatal(calls, err)
	}
}

func TestTildeRowsAndAdapterCommands(t *testing.T) {
	for _, row := range [][2]string{{"~/Projects", "/home/someone/Projects"}, {"/absolute/path", "/absolute/path"}, {"~", "~"}} {
		if got, err := expandHome(row[0], "/home/someone"); err != nil || got != row[1] {
			t.Fatal(row, got, err)
		}
	}
	if _, err := expandHome("~/Projects", ""); err == nil {
		t.Fatal("expanded without HOME")
	}

	list := func(items ...string) []jsontext.Value {
		values := []jsontext.Value{}
		for _, item := range items {
			values = append(values, jsontext.Value(item))
		}
		return values
	}
	repeated := func(item string) []jsontext.Value {
		var items []string
		for range 65 {
			items = append(items, item)
		}
		return list(items...)
	}
	must(t, checkDebugRequests(list(`{"command":"threads"}`)))
	for _, bad := range []string{`{"command":"runInTerminal"}`, `{"command":""}`, `{"arguments":{}}`, `{"command":"evaluate"}`,
		`{"command":"evaluate","arguments":{"expression":""}}`, `{"command":"threads","arguments":"text"}`} {
		if checkDebugRequests(list(bad)) == nil {
			t.Error("accepted", bad)
		}
	}
	browser := func(command string) error { return checkBrowserFields(members(jsontext.Value(command))) }
	must(t, browser(`{"command":"read"}`))
	must(t, browser(`{"command":"navigate","url":"https://example.test/"}`))
	for _, bad := range []string{`{"command":"upload"}`, `{"command":"download"}`, `{"command":"navigate"}`, `{"command":"click"}`,
		`{"command":"type","selector":"#name"}`, `{"command":"evaluate"}`, `{"command":"evaluate","text":"   "}`,
		`{"command":"screenshot"}`, `{"command":"wait","milliseconds":10001}`, `{"command":"read","script":"x"}`, `{"arguments":{}}`} {
		if browser(bad) == nil {
			t.Error("accepted", bad)
		}
	}
	if checkDebugRequests(nil) == nil || checkDebugRequests(repeated(`{"command":"threads"}`)) == nil {
		t.Fatal("count limit not applied")
	}
}

func TestApprovalPendingHasNoDeadline(t *testing.T) {
	gate := NewApprovals("session", jsontext.Value(`{}`))
	reply := make(chan approvalReply, 1)
	gate.state.pending = &pendingApproval{id: "id", digest: "digest", reply: reply}
	must(t, gate.Answer("session", "id", "digest", true))
	if got := <-reply; !got.allow || got.remember {
		t.Fatal(got)
	}
}

func TestSessionPageCountAndQuotaReason(t *testing.T) {
	path := filepath.Join(t.TempDir(), "session.jsonl")
	line := func(text string) string {
		data, err := encodeJournalLine(1, mustJSON(map[string]any{"type": "message", "message": models.UserMessage(text)}))
		must(t, err)
		return string(data)
	}
	must(t, os.WriteFile(path, []byte(line("first")), 0o600))
	count := func(pages int, preview string) {
		t.Helper()
		got, last, err := sessionPageCount(path)
		if err != nil || got != pages || last != preview {
			t.Fatal(got, last, err)
		}
	}
	count(1, "first")
	count(1, "first")
	add := func(text string) {
		t.Helper()
		file, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0)
		must(t, err)
		_, err = file.WriteString(text)
		must(t, err)
		must(t, file.Close())
	}
	add(line("second"))
	count(2, "second")
	add(`{"entry":`)
	count(2, "second")
	must(t, os.Remove(path))
	if _, _, err := sessionPageCount(path); err == nil {
		t.Fatal("counted a deleted journal")
	}

	for err, want := range map[error]string{
		models.QuotaStatusError(429): "rate limited", models.ErrQuotaNetwork: "network error", context.Canceled: "timed out",
	} {
		if got := quotaErrorText(err); got != want {
			t.Error(err, got)
		}
	}
}
