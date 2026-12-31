package server

import (
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

const askTurn = `[
	{"reply":{"text":"","tool_calls":[{"id":"c0","name":"discover_resources","arguments":{"type":"Tool","load":"ask_user_question"}}],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"tool_use"}},
	{"reply":{"text":"","tool_calls":[{"id":"c1","name":"ask_user_question","arguments":{"question":"Which one?","options":["a","b"]}}],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"tool_use"}},
	{"reply":{"text":"done"}}]`

func TestQuestionsAnswerOnceAndDisconnectStopsTheWait(t *testing.T) {
	server, input, output, _ := startTestServer(t, askTurn)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	result(t, call(t, input, output, "prompt", protocol.PromptCommand{Text: "ask me"}))
	question, _ := nextEvent(t, output, "question_state")["question"].(map[string]any)
	id, _ := question["id"].(string)
	session, _ := question["session_id"].(string)
	answer := protocol.QuestionAnswer{QuestionID: id, Session: session, Selections: []uint{1}}
	for name, forged := range map[string]protocol.QuestionAnswer{
		"question": {QuestionID: "forged", Session: session, Selections: []uint{1}},
		"session":  {QuestionID: id, Session: "forged", Selections: []uint{1}},
		"choice":   {QuestionID: id, Session: session, Selections: []uint{2}},
	} {
		if reply := call(t, input, output, name, protocol.AnswerQuestionCommand{QuestionAnswer: forged}); reply["error"] == nil {
			t.Fatal(name, reply)
		}
	}
	result(t, call(t, input, output, "answer", protocol.AnswerQuestionCommand{QuestionAnswer: answer}))
	if reply := call(t, input, output, "again", protocol.AnswerQuestionCommand{QuestionAnswer: answer}); reply["error"] == nil {
		t.Fatal("answered twice", reply)
	}
	nextEvent(t, output, "turn_finished")
	// The journal keeps the answer for a resumed session.
	records, _, err := harness.ReadLiveLite(server.app.Snapshot()["state_dir"].(string), session)
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := harness.AnsweredQuestions(records)[id]; !ok {
		t.Fatal("the answer was not recorded")
	}
}

func TestDisconnectCancelsAWaitingQuestion(t *testing.T) {
	_, input, output, done := startTestServer(t, askTurn)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	result(t, call(t, input, output, "prompt", protocol.PromptCommand{Text: "ask me"}))
	nextEvent(t, output, "question_state")
	_ = input.Close()
	go func() {
		for {
			if _, err := output.ReadString('\n'); err != nil {
				return
			}
		}
	}()
	select {
	case err := <-done:
		testutil.Check(t, err)
	case <-time.After(10 * time.Second):
		t.Fatal("the server waits for the question")
	}
}
