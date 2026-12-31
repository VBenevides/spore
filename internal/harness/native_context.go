package harness

import (
	"context"
	"encoding/json/jsontext"
	"slices"
	"sync"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
)

// ConfiguredContextManager constructs the host compaction policy. It never
// selects a provider, account, credential, or sandbox.
func ConfiguredContextManager(config *Config, provider models.Provider) *ContextManager {
	return NewContextManager(provider).WithContextPrune(config.ContextPrune).
		WithCompactReserveTokens(int(config.CompactReserveTokens)).
		WithCompactThresholdPercent(int(config.CompactThresholdPct)).
		WithCompactAfterTokens(int(config.CompactAfterTokens)).
		WithCompactKeepRecentTokens(int(config.CompactKeepRecent)).
		WithCompactSummaryTokens(int(config.CompactSummaryTokens)).
		WithStaleToolChars(config.StaleToolChars)
}

// NativeContext selects an ephemeral slim view or the existing host pass.
func NativeContext(config *Config, provider models.Provider, host agent.ContextPass) agent.ContextPass {
	if config.AgentBackend.Source("context") != agent.SourceSlim {
		return host
	}
	if host == nil {
		host = ConfiguredContextManager(config, provider)
	} else if _, ok := host.CompactionPolicy(); !ok {
		host = ConfiguredContextManager(config, provider)
	}
	return &SlimContext{provider: provider, policy: host}
}

// SlimContext retains durable history and verifies its prefix before applying a
// provider-only projection. Policy belongs to the host, not the slim contract.
type SlimContext struct {
	agent.NoContext
	provider models.Provider
	policy   agent.ContextPass
	mu       sync.Mutex
	original []models.Message
	visible  []models.Message
	hasView  bool
}

func cloneContextMessages(messages []models.Message) []models.Message {
	result := slices.Clone(messages)
	for i := range result {
		result[i].ToolCalls = slices.Clone(result[i].ToolCalls)
		for j := range result[i].ToolCalls {
			result[i].ToolCalls[j].Arguments = result[i].ToolCalls[j].Arguments.Clone()
		}
		result[i].Images = slices.Clone(result[i].Images)
		for j := range result[i].Images {
			if p := result[i].Images[j].Source; p != nil {
				v := *p
				result[i].Images[j].Source = &v
			}
		}
		result[i].ProviderData = result[i].ProviderData.Clone()
		if p := result[i].ToolCallID; p != nil {
			v := *p
			result[i].ToolCallID = &v
		}
	}
	return result
}

func (s *SlimContext) CompactionPolicy() (agent.CompactionPolicy, bool) {
	return s.policy.CompactionPolicy()
}
func (s *SlimContext) Observe(usage models.Usage)        { s.policy.Observe(usage) }
func (s *SlimContext) ResetCompactionMeasurement()       { s.policy.ResetCompactionMeasurement() }
func (s *SlimContext) CompactionRequestedNow() bool      { return s.policy.CompactionRequestedNow() }
func (*SlimContext) ParallelCompaction() bool            { return true }
func (*SlimContext) BackgroundCompactionIsDurable() bool { return false }
func (s *SlimContext) ValidateCompactedRequest(request models.Request) error {
	return validateCompactedRequest(request, s.provider.Model())
}

func (s *SlimContext) ModelView(request models.Request) (models.Request, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.hasView {
		return cloneRequestMessages(request), nil
	}
	if len(request.Messages) < len(s.original) || !jsonEqual(mustJSON(request.Messages[:len(s.original)]), mustJSON(s.original)) {
		return models.Request{}, models.InvalidError("The Spore context view does not match durable history.")
	}
	request.Messages = append(cloneContextMessages(s.visible), cloneContextMessages(request.Messages[len(s.original):])...)
	return request, nil
}

func (s *SlimContext) summarize(ctx context.Context, plan *agent.Compaction, messages []models.Message) ([]models.Message, []string, []models.Usage, error) {
	usage := []models.Usage{}
	summaries := []string{}
	provider := s.provider
	if quiet := provider.WithoutReasoning(); quiet != nil {
		provider = quiet
	}
	for _, request := range plan.Requests {
		if ctx.Err() != nil {
			return nil, nil, usage, models.ErrCancelled
		}
		reply, err := agent.SummaryReply(ctx, provider, request, &usage)
		if err != nil {
			return nil, nil, usage, err
		}
		summaries = append(summaries, reply.Text)
	}
	if ctx.Err() != nil {
		return nil, nil, usage, models.ErrCancelled
	}
	return plan.Finish(messages, summaries), summaries, usage, nil
}

func (s *SlimContext) prepare(ctx context.Context, request models.Request, force bool) (models.Request, []models.Usage, bool, error) {
	if err := request.CheckImages(); err != nil {
		return models.Request{}, nil, false, err
	}
	view, err := s.ModelView(request)
	if err != nil {
		return models.Request{}, nil, false, err
	}
	if ctx.Err() != nil {
		return models.Request{}, nil, false, models.ErrCancelled
	}
	policy, ok := s.CompactionPolicy()
	if !ok || (!force && !policy.ShouldCompact(view)) {
		return request, nil, false, nil
	}
	plan := agent.PrepareCompaction(view.Messages, int(policy.KeepRecentTokens), int(s.provider.Model().OutputTokens), int(policy.SummaryTokens))
	if plan == nil {
		return request, nil, false, nil
	}
	messages, _, usage, err := s.summarize(ctx, plan, view.Messages)
	if err != nil {
		return models.Request{}, usage, false, err
	}
	s.mu.Lock()
	s.original = cloneContextMessages(request.Messages)
	s.visible = cloneContextMessages(messages)
	s.hasView = true
	s.mu.Unlock()
	s.ResetCompactionMeasurement()
	return request, usage, true, nil
}

func (s *SlimContext) Prepare(ctx context.Context, request models.Request, _ []jsontext.Value, _ chan<- agent.Event) (models.Request, []models.Usage, error) {
	result, usage, _, err := s.prepare(ctx, request, false)
	return result, usage, err
}
func (s *SlimContext) Recover(ctx context.Context, request models.Request, _ []jsontext.Value, _ chan<- agent.Event) (*models.Request, []models.Usage, error) {
	result, usage, compacted, err := s.prepare(ctx, request, true)
	if err != nil || !compacted {
		return nil, usage, err
	}
	return &result, usage, nil
}

func (s *SlimContext) StartBackgroundCompaction(ctx context.Context, request models.Request, _ []jsontext.Value, split int, _ chan<- agent.Event) *agent.BackgroundCompaction {
	if split <= 0 || split >= len(request.Messages) {
		return nil
	}
	visible, err := s.ModelView(request)
	if err != nil {
		return nil
	}
	visibleSplit := len(visible.Messages) - (len(request.Messages) - split)
	if visibleSplit <= 0 {
		return nil
	}
	policy, ok := s.CompactionPolicy()
	if !ok || !policy.ShouldCompact(visible) {
		return nil
	}
	prefix := cloneContextMessages(visible.Messages[:visibleSplit])
	plan := agent.PrepareCompaction(prefix, int(policy.KeepRecentTokens), int(s.provider.Model().OutputTokens), int(policy.SummaryTokens))
	if plan == nil {
		return nil
	}
	worker, cancel := context.WithCancel(ctx)
	result := make(chan agent.CompactionResult, 1)
	go func() {
		defer close(result)
		defer func() {
			if recover() != nil {
				result <- agent.CompactionResult{Err: models.ProviderError("background compaction task stopped before reporting")}
			}
		}()
		view, summaries, usage, err := s.summarize(worker, plan, prefix)
		var prepared *agent.PreparedCompaction
		if err == nil {
			prepared = &agent.PreparedCompaction{Prefix: view, Summary: summaries[len(summaries)-1]}
		}
		result <- agent.CompactionResult{Prepared: prepared, Usage: usage, Err: err}
	}()
	return agent.NewBackgroundCompaction(result, cancel)
}

func (s *SlimContext) CommitEphemeralCompaction(prepared agent.PreparedCompaction, live []models.Message, interactionStart int) error {
	if interactionStart < 0 || interactionStart > len(live) {
		return models.InvalidError("invalid compaction interaction boundary")
	}
	s.mu.Lock()
	s.original = cloneContextMessages(live)
	s.visible = append(cloneContextMessages(prepared.Prefix), cloneContextMessages(live[interactionStart:])...)
	s.hasView = true
	s.mu.Unlock()
	s.ResetCompactionMeasurement()
	return nil
}

var _ agent.ContextPass = (*SlimContext)(nil)
