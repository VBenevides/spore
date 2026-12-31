// Questions carry answers only. They never authorize execution.
package harness

import (
	"context"
	"encoding/json/jsontext"
	"fmt"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

var nextQuestion atomic.Uint64

type QuestionState struct {
	SessionID string
	Question  *protocol.Question
}

func cloneQuestionState(value QuestionState) QuestionState {
	if value.Question != nil {
		question := *value.Question
		question.Options = slices.Clone(question.Options)
		value.Question = &question
	}
	return value
}

type pendingQuestion struct {
	question protocol.Question
	answer   chan protocol.QuestionAnswer
}

// Questions owns one pending question and starts no goroutine when constructed.
type Questions struct {
	mu      sync.Mutex
	session string
	pending *pendingQuestion
	changed *latestWatch[QuestionState]
	timeout time.Duration
}

func NewQuestions(session string) *Questions {
	return &Questions{session: session, changed: newLatestWatch(QuestionState{SessionID: session}, cloneQuestionState), timeout: 300 * time.Second}
}
func (q *Questions) Subscribe() *Subscription[QuestionState] { return q.changed.subscribe() }
func (q *Questions) Select(session string) error {
	q.mu.Lock()
	defer q.mu.Unlock()
	q.session = session
	if q.pending != nil {
		close(q.pending.answer)
		q.pending = nil
		q.changed.publish(QuestionState{SessionID: session})
	}
	return nil
}
func (q *Questions) Close() error {
	q.mu.Lock()
	defer q.mu.Unlock()
	if q.pending != nil {
		close(q.pending.answer)
		q.pending = nil
		q.changed.publish(QuestionState{SessionID: q.session})
	}
	return nil
}
func questionDenied(message string) error {
	return &sandbox.Error{Kind: sandbox.KindDenied, Message: message}
}
func (q *Questions) Answer(answer protocol.QuestionAnswer) error {
	if err := answer.Validate(); err != nil {
		return questionDenied(err.Error())
	}
	q.mu.Lock()
	defer q.mu.Unlock()
	pending := q.pending
	if pending == nil {
		return questionDenied("no question is pending")
	}
	question := pending.question
	if answer.Session != q.session || answer.QuestionID != question.ID {
		return questionDenied("stale question identity")
	}
	if !answer.Cancel {
		choices := len(answer.Selections)
		if answer.Custom != nil {
			choices++
		}
		invalid := choices == 0 || (!question.Multiple && choices != 1) || (answer.Custom != nil && !question.AllowCustom)
		for _, selection := range answer.Selections {
			invalid = invalid || selection >= uint(len(question.Options))
		}
		if invalid {
			return questionDenied("answer does not match the question choices")
		}
	}
	answer.Selections = slices.Clone(answer.Selections)
	if answer.Custom != nil {
		custom := *answer.Custom
		answer.Custom = &custom
	}
	q.pending = nil
	q.changed.publish(QuestionState{SessionID: q.session})
	pending.answer <- answer
	return nil
}

type questionArguments struct {
	protocol.Closed
	Question    string   `json:"question"`
	Options     []string `json:"options"`
	Multiple    bool     `json:"multiple" wire:"default"`
	AllowCustom bool     `json:"allow_custom" wire:"default"`
}

func (q *Questions) ask(ctx context.Context, args questionArguments) (string, error) {
	if ctx.Err() != nil {
		return "", sandbox.ErrCancelled
	}
	q.mu.Lock()
	if q.pending != nil {
		q.mu.Unlock()
		return "", questionDenied("another question is pending")
	}
	question := protocol.Question{ID: fmt.Sprintf("q-%d-%d-%d", os.Getpid(), time.Now().UnixNano(), nextQuestion.Add(1)), SessionID: q.session, Text: args.Question, Options: slices.Clone(args.Options), Multiple: args.Multiple, AllowCustom: true}
	if err := question.Validate(); err != nil {
		q.mu.Unlock()
		return "", questionDenied(err.Error())
	}
	pending := &pendingQuestion{question: question, answer: make(chan protocol.QuestionAnswer, 1)}
	q.pending = pending
	q.changed.publish(QuestionState{SessionID: q.session, Question: &question})
	q.mu.Unlock()
	defer func() {
		q.mu.Lock()
		defer q.mu.Unlock()
		if q.pending == pending {
			q.pending = nil
			q.changed.publish(QuestionState{SessionID: q.session})
		}
	}()
	timer := time.NewTimer(q.timeout)
	defer timer.Stop()
	var answer protocol.QuestionAnswer
	select {
	case value, ok := <-pending.answer:
		if !ok {
			return "", sandbox.ErrCancelled
		}
		answer = value
	case <-ctx.Done():
		return "", sandbox.ErrCancelled
	case <-timer.C:
		return "", &sandbox.Error{Kind: sandbox.KindFailed, Message: "question timed out after 300 seconds"}
	}
	selected := []string{}
	for _, index := range answer.Selections {
		selected = append(selected, question.Options[index])
	}
	return string(mustJSON(map[string]any{"cancelled": answer.Cancel, "selected": selected, "custom": answer.Custom})), nil
}
func (*Questions) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: "ask_user_question", Description: "Ask the user to select explicit choices or give a free-form custom answer. A custom answer is always offered as the final option. One pending question, with a five-minute deadline. Answers do not grant execution permission.", Parameters: jsontext.Value(`{"type":"object","additionalProperties":false,"required":["question","options"],"properties":{"question":{"type":"string","maxLength":2000},"options":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"string","maxLength":256}},"multiple":{"type":"boolean"}}}`)}
}
func (*Questions) ReadOnly() bool { return true }
func (q *Questions) Execute(ctx context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	var args questionArguments
	if err := protocol.Decode(arguments, &args); err != nil {
		return "", questionDenied(err.Error())
	}
	return q.ask(ctx, args)
}

var _ agent.Tool = (*Questions)(nil)
