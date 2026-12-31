package agent

import (
	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Event is one observable step of a turn. Most events are the protocol events
// that the server forwards. The types below differ from the protocol.
type Event = protocol.EventKind

// ApprovalRequestedEvent holds the request of the approval gate.
type ApprovalRequestedEvent struct {
	Request jsontext.Value `json:"request"`
}

// PromptSavedEvent reports the saved prompt.
type PromptSavedEvent struct {
	PromptID uint64 `json:"prompt_id"`
	Total    uint   `json:"total"`
	Archived *bool  `json:"archived"`
}

// BtwSavedEvent reports a saved side conversation.
type BtwSavedEvent struct {
	PromptID uint64 `json:"prompt_id"`
	Index    uint   `json:"index"`
	Total    uint   `json:"total"`
}

// ContextCommittedEvent reports a committed context checkpoint.
type ContextCommittedEvent struct {
	Through        uint64           `json:"through"`
	ActiveFrom     uint64           `json:"active_from"`
	Summary        string           `json:"summary"`
	PreservedUsers []models.Message `json:"preserved_users"`
}

func (ApprovalRequestedEvent) EventName() string { return "approval_requested" }
func (PromptSavedEvent) EventName() string       { return "prompt_saved" }
func (BtwSavedEvent) EventName() string          { return "btw_saved" }
func (ContextCommittedEvent) EventName() string  { return "context_committed" }
