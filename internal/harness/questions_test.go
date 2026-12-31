package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"runtime"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

type questionResult struct {
	text string
	err  error
}

func startQuestion(t *testing.T, owner *Questions, ctx context.Context, args string) (<-chan questionResult, protocol.Question) {
	t.Helper()
	subscription := owner.Subscribe()
	t.Cleanup(subscription.Close)
	<-subscription.Values
	result := make(chan questionResult, 1)
	go func() {
		text, err := owner.Execute(ctx, jsontext.Value(args), nil)
		result <- questionResult{text, err}
	}()
	select {
	case state := <-subscription.Values:
		if state.Question == nil {
			t.Fatal("missing pending question")
		}
		return result, *state.Question
	case failure := <-result:
		t.Fatal(failure.err)
	case <-time.After(2 * time.Second):
		t.Fatal("question did not start")
	}
	return nil, protocol.Question{}
}
func receiveQuestionResult(t *testing.T, result <-chan questionResult) questionResult {
	t.Helper()
	select {
	case answer := <-result:
		return answer
	case <-time.After(2 * time.Second):
		t.Fatal("question did not finish")
	}
	return questionResult{}
}
func TestQuestionsChoiceValidationAndCustomAnswer(t *testing.T) {
	questions := NewQuestions("s")
	defer testutil.Close(t, questions)
	result, question := startQuestion(t, questions, context.Background(), `{"question":"Choose","options":["one","two"],"allow_custom":false}`)
	if !question.AllowCustom {
		t.Fatal("legacy flag removed custom answer")
	}
	custom := "free text is not an approval grant"
	for _, answer := range []protocol.QuestionAnswer{
		{Session: "other", QuestionID: question.ID, Selections: []uint{0}},
		{Session: "s", QuestionID: "stale", Selections: []uint{0}},
		{Session: "s", QuestionID: question.ID, Selections: []uint{8}},
		{Session: "s", QuestionID: question.ID, Selections: []uint{0, 0}},
		{Session: "s", QuestionID: question.ID, Selections: []uint{0, 1}},
		{Session: "s", QuestionID: question.ID, Selections: []uint{0}, Custom: &custom},
		{Session: "s", QuestionID: question.ID},
	} {
		if err := questions.Answer(answer); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatalf("accepted invalid answer: %v", err)
		}
	}
	if err := questions.Answer(protocol.QuestionAnswer{Session: "s", QuestionID: question.ID, Custom: &custom}); err != nil {
		t.Fatal(err)
	}
	answer := receiveQuestionResult(t, result)
	if answer.err != nil || !jsonEqual([]byte(answer.text), mustJSON(map[string]any{"cancelled": false, "selected": []string{}, "custom": custom})) {
		t.Fatal(answer)
	}
	if err := questions.Answer(protocol.QuestionAnswer{Session: "s", QuestionID: question.ID, Custom: &custom}); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("replayed answer accepted")
	}
}
func TestQuestionsMultipleCancelAndLifecycle(t *testing.T) {
	for _, operation := range []string{"answer", "cancel answer", "cancel context", "select", "close", "timeout"} {
		t.Run(operation, func(t *testing.T) {
			owner := NewQuestions("s")
			defer testutil.Close(t, owner)
			if operation == "timeout" {
				owner.timeout = time.Millisecond
			}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			result, question := startQuestion(t, owner, ctx, `{"question":"Choose","options":["one","two"],"multiple":true}`)
			switch operation {
			case "answer":
				if err := owner.Answer(protocol.QuestionAnswer{Session: "s", QuestionID: question.ID, Selections: []uint{1, 0}}); err != nil {
					t.Fatal(err)
				}
			case "cancel answer":
				if err := owner.Answer(protocol.QuestionAnswer{Session: "s", QuestionID: question.ID, Cancel: true}); err != nil {
					t.Fatal(err)
				}
			case "cancel context":
				cancel()
			case "select":
				if err := owner.Select("other"); err != nil {
					t.Fatal(err)
				}
			case "close":
				testutil.Close(t, owner)
			}
			answer := receiveQuestionResult(t, result)
			switch operation {
			case "answer":
				if answer.err != nil || answer.text != `{"cancelled":false,"custom":null,"selected":["two","one"]}` {
					t.Fatal(answer)
				}
			case "cancel answer":
				if answer.err != nil || answer.text != `{"cancelled":true,"custom":null,"selected":[]}` {
					t.Fatal(answer)
				}
			case "timeout":
				if !errors.Is(answer.err, sandbox.ErrFailed) {
					t.Fatal(answer)
				}
			default:
				if !errors.Is(answer.err, sandbox.ErrCancelled) {
					t.Fatal(answer)
				}
			}
			if err := owner.Answer(protocol.QuestionAnswer{Session: "s", QuestionID: question.ID, Cancel: true}); !errors.Is(err, sandbox.ErrDenied) {
				t.Fatal("pending question survived cleanup")
			}
		})
	}
}
func TestQuestionsOnePendingAndStrictArguments(t *testing.T) {
	owner := NewQuestions("s")
	defer testutil.Close(t, owner)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	pending, _ := startQuestion(t, owner, ctx, `{"question":"Q","options":["one"]}`)
	if _, err := owner.Execute(ctx, jsontext.Value(`{"question":"second","options":["two"]}`), nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("parallel question accepted")
	}
	cancel()
	receiveQuestionResult(t, pending)
	for _, args := range []string{`{}`, `{"question":"Q","options":[]}`, `{"question":"Q","options":["same","same"]}`, `{"question":"Q","options":["one"],"grant":true}`} {
		if _, err := owner.Execute(context.Background(), jsontext.Value(args), nil); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatalf("args %s: %v", args, err)
		}
	}
}
func TestQuestionSelectionCannotClearNewPendingQuestion(t *testing.T) {
	owner := NewQuestions("first")
	defer testutil.Close(t, owner)
	for index := 0; index < 20; index++ {
		first, _ := startQuestion(t, owner, context.Background(), `{"question":"old","options":["one"]}`)
		session := fmt.Sprint("s", index)
		testutil.Check(t, owner.Select(session))
		second, question := startQuestion(t, owner, context.Background(), `{"question":"new","options":["one"]}`)
		receiveQuestionResult(t, first)
		if err := owner.Answer(protocol.QuestionAnswer{Session: session, QuestionID: question.ID, Selections: []uint{0}}); err != nil {
			t.Fatal(err)
		}
		if result := receiveQuestionResult(t, second); result.err != nil {
			t.Fatal(result.err)
		}
	}
}
func TestQuestionsConstructionAndWatchNeedNoGoroutine(t *testing.T) {
	baseline := runtime.NumGoroutine()
	owner := NewQuestions("s")
	subscription := owner.Subscribe()
	initial := <-subscription.Values
	if initial.SessionID != "s" || initial.Question != nil {
		t.Fatal(initial)
	}
	testutil.Close(t, owner)
	subscription.Close()
	subscription.Close()
	if runtime.NumGoroutine() > baseline {
		t.Fatal("disabled question owner started a goroutine")
	}
}
