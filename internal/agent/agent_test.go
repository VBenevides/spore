package agent

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"slices"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

type memoryStore struct {
	records []jsontext.Value
	fail    error
}

func (s *memoryStore) Records() []jsontext.Value { return s.records }
func (s *memoryStore) RecordCount() int          { return len(s.records) }
func (s *memoryStore) Append(record jsontext.Value) error {
	if s.fail != nil {
		return s.fail
	}
	s.records = append(s.records, record)
	return nil
}

func TestShortDescription(t *testing.T) {
	for _, n := range []int{199, 200, 201} {
		input := strings.Repeat("界", n)
		output := ShortDescription(input)
		if got := len([]rune(output)); got != min(n, 200) || (n <= 200) != (output == input) || (n > 200) != strings.HasSuffix(output, "…") {
			t.Error(n, got)
		}
	}
	if ShortDescription(" a\n\rb\t c ") != "a b c" || ShortDescription(" \t\n") != "No description provided." {
		t.Error("whitespace")
	}
}

func TestJournal(t *testing.T) {
	archived := jsontext.Value("[" + strconv.Itoa(ArchivedTag) + ",0,1]")
	for record, want := range map[string][2]string{
		string(archived): {"message", "assistant"},
		`{"type":"message","message":{"role":"user"}}`: {"message", "user"},
		`{"type":"x","role":"tool"}`:                   {"x", "tool"},
		`{"type":1,"message":2}`:                       {"", ""},
		`[1,0,0]`:                                      {"", ""},
	} {
		if got := [2]string{RecordKind(jsontext.Value(record)), RecordRole(jsontext.Value(record))}; got != want {
			t.Error(record, got)
		}
	}
	record := ContinuationRecord("go on")
	if string(record) != `{"text":"go on","type":"continuation"}` {
		t.Error(string(record))
	}
	if message, err := ContinuationMessage(record); err != nil || message.Text != "go on" {
		t.Error(message, err)
	}
	for _, bad := range []string{
		`{"type":"continuation","text":" "}`, `{"type":"continuation"}`,
		`{"type":"continuation","text":"a","more":1}`,
		`{"type":"continuation","text":"` + strings.Repeat("a", MaxContinuationText+1) + `"}`,
	} {
		if ValidateContinuations([]jsontext.Value{jsontext.Value(bad)}) == nil {
			t.Error("accepted", bad[:30])
		}
	}
}

func TestSteering(t *testing.T) {
	var s Steering
	if _, err := s.Queue("t", SteeringInput{"a", "x"}); err == nil {
		t.Error("queued without a turn")
	}
	if s.Begin("t") != nil || s.Begin("u") == nil {
		t.Fatal("begin")
	}
	for _, bad := range []SteeringInput{{"", "x"}, {"a b", "x"}, {"é", "x"}, {"a", " "}, {"a", strings.Repeat("x", 8193)}} {
		if _, err := s.Queue("t", bad); err == nil {
			t.Error("accepted", bad.ID)
		}
	}
	for i := range 8 {
		if _, err := s.Queue("t", SteeringInput{strconv.Itoa(i), "x"}); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := s.Queue("t", SteeringInput{"9", "x"}); err == nil {
		t.Error("over the limit")
	}
	if _, err := s.Queue("t", SteeringInput{"0", "other"}); err == nil {
		t.Error("reused identity")
	}
	store := &memoryStore{fail: errors.New("disk full")}
	history := []models.Message{models.UserMessage("prompt")}
	if applied, err := s.apply(1, store, history); len(applied) != 0 || err == nil || history[0].Text != "prompt" {
		t.Error("applied without a journal", applied, err)
	}
	store.fail = nil
	store.records = []jsontext.Value{jsontext.Value(`{"type":"message","message":{"role":"user"}}`)}
	applied, err := s.apply(1, store, history)
	if err != nil || len(applied) != 8 || s.pending() || !strings.HasSuffix(history[0].Text, "interaction]\nx") {
		t.Error(applied, err)
	}
	if done, err := s.Queue("t", SteeringInput{"0", "x"}); !done || err != nil {
		t.Error("repeat", done, err)
	}
	if err := ValidateSteeringRecords(store.records); err != nil {
		t.Error(err)
	}
	for _, bad := range [][]jsontext.Value{
		store.records[1:2],
		append(slices.Clone(store.records[:2]), store.records[1]),
		{store.records[0], jsontext.Value(`{"type":"interaction_timing"}`), store.records[1]},
	} {
		if ValidateSteeringRecords(bad) == nil {
			t.Error("accepted", len(bad))
		}
	}
	if len(s.Finish()) != 0 || s.Begin("u") != nil {
		t.Error("finish")
	}
}

func TestErrorsAndCompaction(t *testing.T) {
	ctx, cancel := context.WithCancelCause(context.Background())
	cancel(errors.New("User Cancelled"))
	if got := cancelledError(ctx).Error(); got != "agent stopped: cancelled: User Cancelled" {
		t.Error(got)
	}
	results := make(chan CompactionResult)
	close(results)
	job := NewBackgroundCompaction(results, func() {})
	if first, second := job.Wait(), job.Wait(); !strings.Contains(first.Err.Error(), "stopped before") || !strings.Contains(second.Err.Error(), "consumed") {
		t.Error(first.Err, second.Err)
	}
	measured := uint(5)
	policy := CompactionPolicy{TriggerTokens: 10, MeasuredContextTokens: &measured}
	long := models.Request{System: strings.Repeat("a", 100)}
	if policy.ShouldCompact(long) {
		t.Error("measured usage wins")
	}
	policy.MeasuredContextTokens = nil
	if !policy.ShouldCompact(long) {
		t.Error("estimate")
	}
}
