package server

import (
	"bufio"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

func writeSteps(content string) string {
	return `{"reply":{"tool_calls":[{"id":"` + content + `","name":"write","arguments":{"path":"note.txt","content":"` +
		content + `"}}]}},{"reply":{"text":"done"}}`
}

func planServer(t *testing.T, script string) (*Server, io.WriteCloser, *bufio.Reader) {
	t.Helper()
	server, input, output, _ := startTestServer(t, script, func(c *harness.Config) { c.Mode = policy.ModePlan })
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	return server, input, output
}

// runTurn returns the frames of one turn as text.
func runTurn(t *testing.T, input io.Writer, output *bufio.Reader, id string) string {
	t.Helper()
	result(t, call(t, input, output, id, protocol.PromptCommand{Text: "write it"}))
	var log strings.Builder
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		data, _ := params["data"].(map[string]any)
		for _, value := range data {
			if text, ok := value.(string); ok {
				log.WriteString(text + "\n")
			}
		}
		if params["event"] == "turn_finished" {
			return log.String()
		}
	}
}

func setMode(t *testing.T, input io.Writer, output *bufio.Reader, id, mode string) {
	t.Helper()
	if got := result(t, call(t, input, output, id, protocol.SetModeCommand{Mode: mode})); got["mode"] != mode {
		t.Fatal(got)
	}
}

func TestModeSwitchAppliesBetweenTurns(t *testing.T) {
	server, input, output := planServer(t, `[`+writeSteps("one")+`,`+writeSteps("two")+`,`+writeSteps("three")+`]`)
	note := filepath.Join(server.app.Config().Workspace, "note.txt")
	log := runTurn(t, input, output, "t1")
	if _, err := os.Stat(note); err == nil {
		t.Fatal("PLAN allowed the first write")
	}
	setMode(t, input, output, "act", "exec")
	log += runTurn(t, input, output, "t2")
	setMode(t, input, output, "ask", "plan")
	if state := result(t, call(t, input, output, "state", protocol.StateCommand{})); state["mode"] != "plan" {
		t.Fatal(state["mode"])
	}
	log += runTurn(t, input, output, "t3")
	if text, err := os.ReadFile(note); string(text) != "two" {
		t.Fatal(string(text), err, log)
	}
	records, err := harness.ReadLiveRecords(server.app.Config().StateDir, server.app.SessionID())
	if err != nil {
		t.Fatal(err)
	}
	journal := joined(records)
	exec, plan := strings.Index(journal, `"mode":"exec"`), strings.LastIndex(journal, `"mode":"plan"`)
	if strings.Count(journal, `"type":"mode"`) != 2 || exec < 0 || plan < exec {
		t.Fatal(journal)
	}
	if !strings.Contains(log+journal, "PLAN mode permits writes only under .agent-work/") {
		t.Fatal(log)
	}
}

func TestExecSwitchDuringATurnAllowsTheNextWrite(t *testing.T) {
	step := `[{"reply":{"tool_calls":[{"id":"one","name":"write","arguments":{"path":"note.txt","content":"one"}}]},` +
		`"delay_ms":300},{"reply":{"text":"done"}}]`
	server, input, output := planServer(t, step)
	result(t, call(t, input, output, "1", protocol.PromptCommand{Text: "write it"}))
	setMode(t, input, output, "act", "exec")
	nextEvent(t, output, "turn_finished")
	if text, err := os.ReadFile(filepath.Join(server.app.Config().Workspace, "note.txt")); string(text) != "one" {
		t.Fatal(string(text), err)
	}
}

func TestDelegationTurnsOnWithoutABackend(t *testing.T) {
	input, output := startedServer(t, `[]`)
	if got := result(t, call(t, input, output, "1", protocol.SetDelegationCommand{Enabled: new(true)})); got["enabled"] != true {
		t.Fatal(got)
	}
}
