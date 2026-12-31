package models

import (
	"context"
	"fmt"
	"slices"
	"sync"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

// Step is one reply of the scripted provider.
type Step struct {
	protocol.Closed
	Reply     Reply    `json:"reply" wire:"default"`
	Deltas    []string `json:"deltas" wire:"default"`
	Reasoning string   `json:"reasoning" wire:"default"`
	Error     *string  `json:"error"`
	// Panic tests the panic barrier of the server.
	Panic   *string `json:"panic"`
	DelayMS uint64  `json:"delay_ms" wire:"default"`
}

// Scripted is a provider fixture that never opens a network connection.
type Scripted struct {
	mu       sync.Mutex
	steps    []Step
	requests []Request
}

// NewScripted returns a provider that plays steps in order.
func NewScripted(steps []Step) *Scripted { return &Scripted{steps: slices.Clone(steps)} }

// Requests returns the requests that the provider received.
func (s *Scripted) Requests() []Request {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.requests)
}

// AssertFinished fails when steps remain.
func (s *Scripted) AssertFinished() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.steps) > 0 {
		return InvalidError(fmt.Sprintf("%d script steps remain", len(s.steps)))
	}
	return nil
}

// Model implements Provider.
func (s *Scripted) Model() ModelInfo { return ScriptedModel() }

// SupportsImages implements Provider.
func (s *Scripted) SupportsImages() bool { return true }

// WithoutReasoning implements Provider.
func (s *Scripted) WithoutReasoning() Provider { return nil }

func (s *Scripted) next(request Request) (Step, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.requests = append(s.requests, request)
	if len(s.steps) == 0 {
		return Step{}, InvalidError("unexpected provider call; script exhausted")
	}
	step := s.steps[0]
	s.steps = s.steps[1:]
	return step, nil
}

// Stream implements Provider.
func (s *Scripted) Stream(ctx context.Context, request Request, events chan<- Event) (Reply, error) {
	if ctx.Err() != nil {
		return Reply{}, ErrCancelled
	}
	step, err := s.next(request)
	if err != nil {
		return Reply{}, err
	}
	if step.Panic != nil {
		panic("scripted provider panic: " + *step.Panic)
	}
	select {
	case <-ctx.Done():
		return Reply{}, ErrCancelled
	case <-time.After(time.Duration(step.DelayMS) * time.Millisecond):
	}
	if step.Error != nil {
		return Reply{}, ProviderError(*step.Error)
	}
	list := []Event{FirstResponseEvent{}}
	if step.Reasoning != "" {
		list = append(list, ReasoningDeltaEvent{step.Reasoning})
		step.Reply.Reasoning = step.Reasoning
	}
	for _, delta := range step.Deltas {
		list = append(list, TextDeltaEvent{delta})
	}
	for _, event := range list {
		if err := Send(ctx, events, event); err != nil {
			return Reply{}, err
		}
	}
	return step.Reply, nil
}
