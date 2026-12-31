package server

import (
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

// A question from a running turn must reach the client, or the turn waits for
// its five-minute deadline.
func TestServerReportsQuestions(t *testing.T) {
	_, input, output, _ := startTestServer(t, `[
		{"reply":{"text":"","tool_calls":[{"id":"c0","name":"discover_resources","arguments":{"type":"Tool","load":"ask_user_question"}}],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"tool_use"}},
		{"reply":{"text":"","tool_calls":[{"id":"c1","name":"ask_user_question","arguments":{"question":"Which one?","options":["a","b"]}}],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"tool_use"}},
		{"reply":{"text":"done"}}]`)
	send := func(id string, command protocol.Command) {
		sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: id, Command: command})
	}
	send("1", protocol.InitializeCommand{Version: 1})
	readTestFrame(t, output)
	send("2", protocol.PromptCommand{Text: "ask me"})
	answered := false
	for {
		frame := readTestFrame(t, output)
		if frame["id"] == "3" {
			if frame["error"] != nil {
				t.Fatalf("answer: %v", frame["error"])
			}
			answered = true
		}
		params, _ := frame["params"].(map[string]any)
		if data, _ := params["data"].(map[string]any); data["question"] != nil && params["event"] == "question_state" {
			question, _ := data["question"].(map[string]any)
			id, _ := question["id"].(string)
			session, _ := question["session_id"].(string)
			send("3", protocol.AnswerQuestionCommand{QuestionAnswer: protocol.QuestionAnswer{
				QuestionID: id, Session: session, Selections: []uint{0},
			}})
		}
		if params["event"] == "turn_finished" {
			break
		}
	}
	if !answered {
		t.Fatal("the turn finished without the question")
	}
}
