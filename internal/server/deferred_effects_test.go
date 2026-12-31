package server

import (
	"bufio"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestQuickCancelWithdrawsThePrompt(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[{"reply":{"text":"late"},"delay_ms":20000},{"reply":{"text":"answer"}}]`)
	state := server.app.Config().StateDir
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	session := server.app.SessionID()
	result(t, call(t, input, output, "1", protocol.PromptCommand{Text: "forget this prompt"}))
	saved := nextEvent(t, output, "page_state")
	id := saved["page"].(map[string]any)["prompt_id"]
	result(t, call(t, input, output, "2", protocol.CancelCommand{}))
	if finished := nextEvent(t, output, "turn_finished"); finished["status"] != "cancelled" {
		t.Fatal(finished)
	}
	if withdrawn := nextEvent(t, output, "prompt_withdrawn"); withdrawn["prompt_id"] != id {
		t.Fatal(withdrawn, id)
	}
	current := result(t, call(t, input, output, "3", protocol.StateCommand{}))
	if strings.Contains(fmt.Sprint(current["messages"]), "forget this prompt") || current["page_count"] != float64(0) {
		t.Fatal(current["messages"], current["page_count"])
	}
	restored := func() []string {
		t.Helper()
		records, err := harness.ReadLiveRecords(state, session)
		if err != nil {
			t.Fatal(err)
		}
		messages, err := harness.Restore(records)
		if err != nil || !strings.Contains(joined(records), `"prompt_withdrawn"`) {
			t.Fatal(joined(records), err)
		}
		var texts []string
		for _, message := range messages {
			if message.Role == "user" {
				texts = append(texts, message.Text)
			}
		}
		return texts
	}
	if texts := restored(); len(texts) != 0 {
		t.Fatal("the withdrawn prompt still reaches context", texts)
	}
	result(t, call(t, input, output, "4", protocol.PromptCommand{Text: "fresh prompt"}))
	nextEvent(t, output, "turn_finished")
	if texts := restored(); !slices.Equal(texts, []string{"fresh prompt"}) {
		t.Fatal(texts)
	}
}

func TestReadOnlyHostStillSavesTheApprovalPolicy(t *testing.T) {
	server, input, output, _ := startTestServer(t, `[]`, func(c *harness.Config) { c.ForceReadOnlyHost("fixture") })
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	mode := "off"
	if got := result(t, call(t, input, output, "1", protocol.SetApprovalPolicyCommand{Mode: &mode})); got["approval_policy"] != "off" {
		t.Fatal(got)
	}
	state := result(t, call(t, input, output, "2", protocol.StateCommand{}))
	if state["approval_policy"] != "off" || state["read_only_host"] != true ||
		fmt.Sprint(state["tools"]) != "[read inspect]" {
		t.Fatal(state["approval_policy"], state["read_only_host"], state["tools"])
	}
	saved, err := os.ReadFile(filepath.Join(server.app.Config().StateDir, "approval-policy.json"))
	if err != nil || !strings.Contains(string(saved), "off") {
		t.Fatal(string(saved), err)
	}
}

func TestSavedReserveAppliesWithoutARestart(t *testing.T) {
	input, output := startedServer(t, `[{"reply":{"text":"done"},"delay_ms":1500},{"reply":{"text":"done"}}]`)
	settings := result(t, call(t, input, output, "1", protocol.GetSettingsCommand{}))
	result(t, call(t, input, output, "2", protocol.PromptCommand{Text: "run"}))
	applied := result(t, call(t, input, output, "3", protocol.ApplySettingsCommand{Update: protocol.SettingsUpdate{
		Revision: revision(settings), Changes: changes("compact_reserve_tokens", "12345")}}))
	if applied["deferred"] != true {
		t.Fatal(applied)
	}
	nextEvent(t, output, "turn_finished")
	result(t, call(t, input, output, "4", protocol.PromptCommand{Text: "go"}))
	nextEvent(t, output, "turn_finished")
	state := result(t, call(t, input, output, "5", protocol.StateCommand{}))
	if state["compact_policy"].(map[string]any)["reserve"] != float64(12345) {
		t.Fatal(state["compact_policy"])
	}
}

// turnText returns every frame of the running turn.
func turnText(t *testing.T, output *bufio.Reader) string {
	t.Helper()
	var all strings.Builder
	for {
		frame := readTestFrame(t, output)
		fmt.Fprintln(&all, frame)
		if params, _ := frame["params"].(map[string]any); params["event"] == "turn_finished" {
			return all.String()
		}
	}
}

func TestSavedJobBudgetAppliesToTheNextJob(t *testing.T) {
	step := func(id string, delay int) string {
		return fmt.Sprintf(`{"reply":{"tool_calls":[{"id":%q,"name":"jobs","arguments":{"action":"start","id":%q,`+
			`"command":"sleep 1.2","timeout_ms":5000}}]},"delay_ms":%d},{"reply":{"text":"done"}}`, id, id, delay)
	}
	ids := []string{"job-over", "job-off", "job-busy", "job-after"}
	input, output := startedServer(t, "["+strings.Join([]string{
		step(ids[0], 0), step(ids[1], 0), step(ids[2], 1500), step(ids[3], 0)}, ",")+"]")
	save := func(id string, settings map[string]any, budget string) map[string]any {
		return result(t, call(t, input, output, id, protocol.ApplySettingsCommand{Update: protocol.SettingsUpdate{
			Revision: revision(settings), Changes: changes("job_budget_ms", budget)}}))
	}
	var warned []bool
	for index, budget := range []string{"1000", "0", "", ""} {
		settings := result(t, call(t, input, output, fmt.Sprint("get", index), protocol.GetSettingsCommand{}))
		if budget != "" {
			save(fmt.Sprint("set", index), settings, budget)
		}
		result(t, call(t, input, output, fmt.Sprint("prompt", index), protocol.PromptCommand{Text: "run"}))
		if index == 2 {
			if applied := save("busy", settings, "1000"); applied["deferred"] != true {
				t.Fatal(applied)
			}
		}
		warned = append(warned, strings.Contains(turnText(t, output), "job budget"))
	}
	// Zero removes the warning. The busy turn keeps its budget.
	if !slices.Equal(warned, []bool{true, false, false, true}) {
		t.Fatal(warned)
	}
	listed := fmt.Sprint(result(t, call(t, input, output, "jobs", protocol.ListJobsCommand{})))
	for _, id := range ids {
		if !strings.Contains(listed, id) {
			t.Fatal(id, listed)
		}
	}
}

// bashTurn runs one shell command with approvals off and returns the turn text.
func bashTurn(t *testing.T, command string) (string, string) {
	t.Helper()
	server, input, output, _ := startTestServer(t,
		fmt.Sprintf(`[{"reply":{"tool_calls":[{"id":"run","name":"bash","arguments":{"command":%q}}]}},{"reply":{"text":"done"}}]`, command),
		func(c *harness.Config) { c.Mode = policy.ModeExec })
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	mode := "off"
	result(t, call(t, input, output, "1", protocol.SetApprovalPolicyCommand{Mode: &mode}))
	result(t, call(t, input, output, "2", protocol.PromptCommand{Text: "work"}))
	text := turnText(t, output)
	if strings.Contains(text, "approval_requested") {
		t.Fatal("off asked for approval", text)
	}
	return text, server.app.Config().Workspace
}

func TestApprovalsOffDownloads(t *testing.T) {
	_, workspace := bashTurn(t, "curl --version > download-ran")
	if _, err := os.Stat(filepath.Join(workspace, "download-ran")); err == nil {
		t.Fatal("a blocked download command ran")
	}
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { testutil.Write(t, w, "loopback") }))
	defer local.Close()
	port := local.Listener.Addr().(*net.TCPAddr).Port
	if text, _ := bashTurn(t, fmt.Sprintf("curl -s -m 3 http://127.0.0.1:%d/", port)); !strings.Contains(text, "loopback") {
		t.Fatal(text)
	}
}
