package harness

import (
	"errors"
	"io"
	"os"
	"sort"
	"strings"
	"syscall"
	"unicode/utf8"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Decision is the user's reconciliation decision for an uncertain call.
type Decision string

// Reconciliation decisions.
const (
	DecisionCompleted Decision = "completed"
	DecisionNotRun    Decision = "not_run"
)

type reconciliation struct {
	protocol.Closed
	Kind     string   `json:"type"`
	PromptID uint64   `json:"prompt_id"`
	ToolID   string   `json:"tool_id"`
	Decision Decision `json:"decision"`
	Evidence string   `json:"evidence"`
}

// Uncertain is one tool call without a recorded outcome.
type Uncertain struct {
	PromptID      uint64 `json:"prompt_id"`
	ToolID        string `json:"tool_id"`
	ToolName      string `json:"tool_name"`
	ProposalSaved bool   `json:"proposal_saved"`
	IntentSaved   bool   `json:"intent_saved"`
	OutcomeSaved  bool   `json:"outcome_saved"`
}

func recoveryInvalid(message string) error { return errors.New(message) }

// InspectReconciliation lists unresolved tool calls.
func InspectReconciliation(records []jsontext.Value) ([]Uncertain, error) {
	return inspectParsed(parseSessionRecords(records))
}

func inspectParsed(parsed *parsedRecords) ([]Uncertain, error) {
	var promptID *uint64
	pending := map[string]Uncertain{}
	for index, record := range parsed.records {
		switch parsed.kind(index) {
		case "message", "tool_outcome":
			message, ok := parsed.sessionMessage(index)
			if !ok {
				return nil, recoveryInvalid("invalid message during reconciliation inspection")
			}
			if message.Role == "user" {
				id := uint64(index) + 1
				promptID = &id
			}
			switch message.Role {
			case "assistant":
				for _, call := range message.ToolCalls {
					if _, exists := pending[call.ID]; exists {
						return nil, recoveryInvalid("duplicate unresolved tool call identity")
					}
					if promptID == nil {
						return nil, recoveryInvalid("tool call has no user prompt")
					}
					pending[call.ID] = Uncertain{PromptID: *promptID, ToolID: call.ID, ToolName: call.Name, ProposalSaved: true}
				}
			case "tool":
				if message.ToolCallID != nil {
					delete(pending, *message.ToolCallID)
				} else {
					delete(pending, "")
				}
			}
		case "tool_intent":
			id, ok := recordString(record, "id")
			if !ok {
				return nil, recoveryInvalid("invalid tool intent identity")
			}
			if call, exists := pending[id]; exists {
				call.IntentSaved = true
				pending[id] = call
			} else {
				var prompt uint64
				if promptID != nil {
					prompt = *promptID
				}
				name := "unknown"
				if value, ok := recordString(record, "name"); ok {
					name = value
				}
				pending[id] = Uncertain{PromptID: prompt, ToolID: id, ToolName: name, IntentSaved: true}
			}
		case "tool_reconciliation":
			entry, err := decodeReconciliation(record)
			if err != nil {
				return nil, err
			}
			if entry.Kind != "tool_reconciliation" || strings.TrimSpace(entry.Evidence) == "" ||
				len(entry.Evidence) > 2000 || len(entry.ToolID) > 256 {
				return nil, recoveryInvalid("invalid bounded reconciliation")
			}
			call, exists := pending[entry.ToolID]
			if !exists {
				return nil, recoveryInvalid("reconciliation has no unresolved tool call")
			}
			if !call.ProposalSaved || entry.PromptID == 0 || call.PromptID != entry.PromptID {
				return nil, recoveryInvalid("reconciliation prompt identity mismatch")
			}
			delete(pending, entry.ToolID)
		}
	}
	ids := make([]string, 0, len(pending))
	for id := range pending {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	out := make([]Uncertain, 0, len(ids))
	for _, id := range ids {
		out = append(out, pending[id])
	}
	return out, nil
}

func decodeReconciliation(record jsontext.Value) (reconciliation, error) {
	var entry reconciliation
	if err := protocol.Decode(record, &entry); err != nil {
		return reconciliation{}, recoveryInvalid("invalid reconciliation schema")
	}
	if entry.Decision != DecisionCompleted && entry.Decision != DecisionNotRun {
		return reconciliation{}, recoveryInvalid("invalid reconciliation schema")
	}
	return entry, nil
}

func recoveryMessage(record jsontext.Value) (models.Message, error) {
	entry, err := decodeReconciliation(record)
	if err != nil {
		return models.Message{}, recoveryInvalid("invalid reconciliation record")
	}
	decision := "reported completed"
	notRun := false
	if entry.Decision == DecisionNotRun {
		decision = "reported not run"
		notRun = true
	}
	return models.ToolMessage(entry.ToolID,
		"User reconciliation: "+decision+". This is user-supplied inspection evidence, not a tool execution result. No tool was replayed. Evidence: "+entry.Evidence,
		notRun), nil
}

// ReadEvidence reads a small regular evidence file.
func ReadEvidence(path string) (string, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", err
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return "", err
	}
	if !info.Mode().IsRegular() || info.Size() > 2000 {
		return "", recoveryInvalid("reconciliation evidence must be a regular text file of at most 2000 bytes")
	}
	data, err := io.ReadAll(io.LimitReader(file, 2001))
	if err != nil {
		return "", err
	}
	if len(data) > 2000 || !utf8.Valid(data) {
		return "", recoveryInvalid("reconciliation evidence must be nonempty and at most 2000 bytes")
	}
	text := string(data)
	if strings.TrimSpace(text) == "" {
		return "", recoveryInvalid("reconciliation evidence must be nonempty and at most 2000 bytes")
	}
	return text, nil
}

// RecoveryPath validates a session identity and returns its journal path.
func RecoveryPath(state, session string) (string, error) {
	if !validSessionID(session) {
		return "", recoveryInvalid("invalid reconciliation session identity")
	}
	return SessionPath(state, session), nil
}

// OpenRecovery opens an existing regular session journal.
func OpenRecovery(state, session string) (*Session, error) {
	path, err := RecoveryPath(state, session)
	if err != nil {
		return nil, err
	}
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() {
		if err != nil {
			return nil, err
		}
		return nil, recoveryInvalid("recovery requires an existing regular session journal")
	}
	return OpenSession(path)
}

// Reconcile records one explicit reconciliation.
func Reconcile(session *Session, promptID uint64, toolID string, decision Decision, evidence string) error {
	record := mustJSON(reconciliation{Kind: "tool_reconciliation", PromptID: promptID, ToolID: toolID, Decision: decision, Evidence: evidence})
	records := session.Records()
	for i := len(records) - 1; i >= 0; i-- {
		r := records[i]
		if recordKind(r) != "tool_reconciliation" {
			continue
		}
		pid, _ := recordUint(r, "prompt_id")
		tid, _ := recordString(r, "tool_id")
		if pid == promptID && tid == toolID {
			if jsonEqual(r, record) {
				return nil
			}
			return recoveryInvalid("reconciliation already exists with different evidence or decision")
		}
	}
	candidate := append(append([]jsontext.Value{}, records...), record)
	if _, err := InspectReconciliation(candidate); err != nil {
		return err
	}
	return session.Append(record)
}
