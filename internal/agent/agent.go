package agent

import (
	"context"
	"encoding/json/jsontext"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

// Tool is one capability of the model. A tool can also implement Hidden,
// Snippeter, SessionResetter, ParallelSafe and EarlyStarter.
type Tool interface {
	Definition() models.ToolDefinition
	ReadOnly() bool
	Execute(ctx context.Context, arguments jsontext.Value, environment sandbox.Environment) (string, error)
}

// ArgumentNormalizer validates and canonicalizes input before admission.
// It must be pure and must not grant authorization or execute effects.
type ArgumentNormalizer interface {
	NormalizeArguments(jsontext.Value) (jsontext.Value, error)
}

// Hidden controls schema advertisement only. Tool policy still owns
// authorization.
type Hidden interface{ Exposed() bool }

// Snippeter gives the line of the dynamic <tools> prompt section.
type Snippeter interface{ PromptSnippet() string }

// SessionResetter drops the state of the tool for a new session.
type SessionResetter interface{ ResetSession() }

// ParallelSafe opts in to run together with adjacent read-only calls of the
// same turn. The engine ignores it for tools that change something. Such a
// tool has no observable mutation and no unsynchronized shared state, and it
// does not depend on the results of its siblings.
type ParallelSafe interface{ ParallelSafe() bool }

// EarlyStarter opts in to start while the reply streams. Only effect-free,
// read-only tools can do this.
type EarlyStarter interface{ EarlyStart() bool }

func exposed(tool Tool) bool {
	hidden, ok := tool.(Hidden)
	return !ok || hidden.Exposed()
}

func parallelSafe(tool Tool) bool {
	safe, ok := tool.(ParallelSafe)
	return ok && safe.ParallelSafe()
}

func earlyStart(tool Tool) bool {
	early, ok := tool.(EarlyStarter)
	return ok && early.EarlyStart()
}

// ShortDescription renders bounded discovery text.
func ShortDescription(text string) string {
	text = strings.Join(strings.Fields(text), " ")
	if text == "" {
		return "No description provided."
	}
	if utf8.RuneCountInString(text) <= 200 {
		return text
	}
	return strings.TrimRightFunc(string([]rune(text)[:199]), unicode.IsSpace) + "…"
}

// ToolDescription is the short text of a tool.
func ToolDescription(tool Tool) string {
	if snippet, ok := tool.(Snippeter); ok {
		if text := snippet.PromptSnippet(); strings.TrimSpace(text) != "" {
			return ShortDescription(text)
		}
	}
	text, _, _ := strings.Cut(tool.Definition().Description, ". ")
	return ShortDescription(text)
}

// ToolHook observes tool execution. Hooks run in registration order. They
// cannot grant authorization or change a result. BeforeToolCall can stop the
// call.
type ToolHook interface {
	BeforeToolCall(ctx context.Context, call models.ToolCall) error
	AfterToolCall(ctx context.Context, call models.ToolCall, result string, isError bool)
}

// ApprovalGate asks the user to allow a call. ask is nil when the guard gave
// no context.
type ApprovalGate interface {
	Request(ctx context.Context, call models.ToolCall, ask *policy.Ask, events chan<- Event) (jsontext.Value, error)
}

// FeatureModule adds tools.
type FeatureModule interface {
	Name() string
	// ContractVersion is the host contract. An unsupported version is
	// rejected before activation.
	ContractVersion() uint32
	// Capabilities are declarations, not execution grants.
	Capabilities() []string
	Tools() []Tool
	Activate(ctx context.Context) error
	Shutdown(ctx context.Context) error
}

// SessionStore is the journal of one session.
type SessionStore interface {
	Records() []jsontext.Value
	// RecordCount includes archived entries.
	RecordCount() int
	Append(record jsontext.Value) error
}

// syncGrouper is a journal whose appends can share a sync.
type syncGrouper interface {
	DeferSync() func() error
	Sync() error
}

// CompactionPolicy is the host compaction policy of every loop.
type CompactionPolicy struct {
	TriggerTokens    uint
	KeepRecentTokens uint
	SummaryTokens    uint
	// MeasuredContextTokens is the context that the last reply left. It
	// includes cached input and output.
	MeasuredContextTokens *uint
}

// ShouldCompact reports that the request reached the trigger.
func (p CompactionPolicy) ShouldCompact(request models.Request) bool {
	if p.MeasuredContextTokens != nil {
		return *p.MeasuredContextTokens >= p.TriggerTokens
	}
	return request.EstimatedTokens() >= p.TriggerTokens
}
