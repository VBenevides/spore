// Context checkpoints: which part of the journal is archived, and which
// messages the provider still sees.

package agent

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"math"
	"slices"
	"strconv"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// ContextCheckpoint is a validated transition: the last archived prompt (or
// zero), the first retained journal line, and the literal user instructions
// beside the summary.
type ContextCheckpoint struct {
	Through    uint64
	ActiveFrom uint64
	Summary    string
	// PreservedUsers is nil for a boundary at a whole interaction.
	PreservedUsers []models.Message
}

// CompleteContextGroups reports that each tool call has one result and each
// result has one call.
func CompleteContextGroups(messages []models.Message) bool {
	pending := map[string]bool{}
	for _, message := range messages {
		if message.Role != "tool" && len(pending) > 0 {
			return false
		}
		for _, call := range message.ToolCalls {
			if pending[call.ID] {
				return false
			}
			pending[call.ID] = true
		}
		if message.Role != "tool" {
			if message.ToolCallID != nil {
				return false
			}
			continue
		}
		if len(message.ToolCalls) != 0 || message.ToolCallID == nil || !pending[*message.ToolCallID] {
			return false
		}
		delete(pending, *message.ToolCallID)
	}
	return len(pending) == 0
}

func decodeMessages(value jsontext.Value) ([]models.Message, bool) {
	var raw []jsontext.Value
	if value.Kind() != '[' || json.Unmarshal(value, &raw) != nil {
		return nil, false
	}
	messages := make([]models.Message, len(raw))
	for i, item := range raw {
		if protocol.Decode(item, &messages[i]) != nil {
			return nil, false
		}
	}
	return messages, true
}

// restoreSlimView applies the latest compaction entry to the history. stale
// reports an entry that cannot be used.
func restoreSlimView(entries []jsontext.Value, history []models.Message, historyCount int) (view []models.Message, stale bool, err error) {
	if !CompleteContextGroups(history) {
		return nil, false, errors.New("invalid Spore context history")
	}
	for i := len(entries) - 1; i >= 0; i-- {
		if recordType(entries[i]) != "compaction" {
			continue
		}
		messages, ok := decodeMessages(members(entries[i])["messages"])
		if !ok || historyCount > len(history) {
			return slices.Clone(history), true, nil
		}
		messages = append(messages, history[historyCount:]...)
		if !CompleteContextGroups(messages) {
			return slices.Clone(history), true, nil
		}
		return messages, false, nil
	}
	return slices.Clone(history), false, nil
}

// recordType is the "type" member. It is "" for an archived entry.
func recordType(record jsontext.Value) string {
	// An archived entry is an array, not an object.
	if record.Kind() != '{' {
		return ""
	}
	return ReadHeader(record).Kind
}

func uintMember(object map[string]jsontext.Value, name string) (uint64, bool) {
	n, err := strconv.ParseUint(string(object[name]), 10, 64)
	return n, err == nil
}

// latestPreservedCheckpoint defines the loaded context. A reset clears
// earlier checkpoints.
func latestPreservedCheckpoint(records []jsontext.Value) map[string]jsontext.Value {
	var latest map[string]jsontext.Value
	for _, record := range records {
		switch recordType(record) {
		case "context_checkpoint_reset":
			latest = nil
		case "context_checkpoint":
			if object := members(record); object["preserved_users"].Kind() == '[' {
				latest = object
			}
		}
	}
	return latest
}

func samePreservedUser(expected, actual models.Message) bool {
	images := func(m models.Message) []models.ImagePart {
		out := slices.Clone(m.Images)
		for i := range out {
			out[i].Data = ""
		}
		return out
	}
	expectedImages, actualImages := images(expected), images(actual)
	expected.Images, actual.Images = expectedImages, actualImages
	return sameMessage(expected, actual)
}

func sameMessage(a, b models.Message) bool {
	return string(mustEncode(a)) == string(mustEncode(b))
}

func sameMessages(a, b []models.Message) bool { return slices.EqualFunc(a, b, sameMessage) }

func isUserLine(record jsontext.Value) bool {
	return IsContinuation(record) || isPromptRecord(record)
}

func isPromptRecord(record jsontext.Value) bool {
	return RecordKind(record) == "message" && RecordRole(record) == "user"
}

// ActivePreservedUsers is the number of trailing preserved users of a
// checkpoint that belong to the active interaction.
func ActivePreservedUsers(records []jsontext.Value, through, activeFrom uint64, total int) int {
	if total == 0 {
		return 0
	}
	start := len(records)
	if through <= math.MaxInt {
		start = min(int(through), len(records))
	}
	end := len(records)
	activeEnd := max(activeFrom, 1) - 1
	if activeEnd <= math.MaxInt {
		end = min(int(activeEnd), len(records))
	}
	active := 0
	for i := start; i < end; i++ {
		if isUserLine(records[i]) {
			active++
		}
	}
	return min(active, total)
}

// LoadedCompactionHistory removes archived user messages from a loaded
// history. The summary still stands for them.
func LoadedCompactionHistory(records []jsontext.Value, history []models.Message) []models.Message {
	checkpoint := latestPreservedCheckpoint(records)
	if checkpoint == nil {
		return history
	}
	users, ok := decodeMessages(checkpoint["preserved_users"])
	total := len(users)
	if !ok || total == 0 || len(history) < total+1 || history[0].Role != "assistant" ||
		!slices.EqualFunc(users, history[1:total+1], samePreservedUser) {
		return history
	}
	through, _ := uintMember(checkpoint, "through")
	activeFrom, _ := uintMember(checkpoint, "active_from")
	drop := total - ActivePreservedUsers(records, through, activeFrom, total)
	if drop <= 0 {
		return history
	}
	return slices.Concat(history[:1], history[1+drop:])
}

// CheckpointTransition computes the checkpoint from history to next. It saves
// nothing. It returns nil when nothing changes.
func CheckpointTransition(records []jsontext.Value, history, next []models.Message) (*ContextCheckpoint, error) {
	if sameMessages(next, history) {
		return nil, nil
	}
	history = LoadedCompactionHistory(records, history)
	if sameMessages(next, history) {
		return nil, nil
	}
	if len(next) == 0 {
		return nil, stopped("invalid empty context transition")
	}
	summary, retained := next[0], next[1:]
	if summary.Role != "assistant" || len(summary.ToolCalls) != 0 || summary.ToolCallID != nil ||
		!isNull(summary.ProviderData) || summary.Text == "" {
		return nil, stopped("context transition must retain complete active interactions")
	}
	if split, ok := findSplit(history, retained); ok {
		return checkpointAt(records, history, split, summary)
	}
	return promptCheckpoint(records, history, summary, retained)
}

func isNull(value jsontext.Value) bool { return len(value) == 0 || value.Kind() == 'n' }

// findSplit finds a cut inside the history that keeps every removed user
// message and an exact suffix.
func findSplit(history, retained []models.Message) (int, bool) {
	needed := len(history) - len(retained)
	users := 0
	for split := 1; split < len(history); split++ {
		if history[split-1].Role == "user" {
			users++
		}
		if split-users > needed {
			break
		}
		if retainsSplit(history, retained, split, users) {
			return split, true
		}
	}
	return 0, false
}

func userMessages(messages []models.Message) []models.Message {
	users := []models.Message{}
	for _, message := range messages {
		if message.Role == "user" {
			users = append(users, message)
		}
	}
	return users
}

func retainsSplit(history, retained []models.Message, split, users int) bool {
	suffix := history[split:]
	// A cut before or after a continuation gives the same view. Cut after it,
	// because a suffix that starts there reads as a new prompt.
	return len(retained) == users+len(suffix) &&
		sameMessages(retained[users:], suffix) &&
		sameMessages(retained[:users], userMessages(history[:split])) &&
		(len(suffix) <= 1 || !IsCompactionPrompt(suffix[0]))
}

func checkpointAt(records []jsontext.Value, history []models.Message, split int, summary models.Message) (*ContextCheckpoint, error) {
	suffix := history[split:]
	if !CompleteContextGroups(history[:split]) || !CompleteContextGroups(suffix) {
		return nil, stopped("context transition splits a tool group")
	}
	activeFrom, err := activeBoundary(records, len(suffix))
	if err != nil {
		return nil, err
	}
	skip := 0
	if suffix[0].Role != "user" {
		skip = 1
	}
	var through uint64
	for i := int(activeFrom) - 2; i >= 0; i-- {
		if isPromptRecord(records[i]) {
			if skip == 0 {
				through = uint64(i) + 1
				break
			}
			skip--
		}
	}
	return &ContextCheckpoint{through, activeFrom, summary.Text, userMessages(history[:split])}, nil
}

// activeBoundary is the journal line of the first retained message. It must
// move forward.
func activeBoundary(records []jsontext.Value, retained int) (uint64, error) {
	var positions []uint64
	for i, record := range records {
		switch RecordKind(record) {
		case "message", "tool_outcome", "tool_reconciliation", "continuation":
			positions = append(positions, uint64(i)+1)
		}
	}
	offset := len(positions) - retained
	if offset < 0 || offset >= len(positions) {
		return 0, stopped("context transition lacks journal messages")
	}
	activeFrom := positions[offset]
	for i := len(records) - 1; i >= 0; i-- {
		kind := recordType(records[i])
		if kind == "context_checkpoint_reset" {
			break
		}
		if kind == "context_checkpoint" {
			if previous, ok := uintMember(members(records[i]), "active_from"); ok && activeFrom <= previous {
				return 0, stopped("context transition must advance the retained boundary")
			}
			break
		}
	}
	return activeFrom, nil
}

// promptCheckpoint cuts at a whole interaction.
func promptCheckpoint(records []jsontext.Value, history []models.Message, summary models.Message, retained []models.Message) (*ContextCheckpoint, error) {
	if len(retained) == 0 || retained[0].Role != "user" || len(retained) > len(history) ||
		!sameMessages(history[len(history)-len(retained):], retained) {
		return nil, stopped("context transition must preserve user instructions and an exact complete suffix")
	}
	// This boundary maps user messages to prompts one for one. A continuation
	// is not a prompt, so it would move or drop context.
	if slices.ContainsFunc(records, IsContinuation) {
		return nil, stopped("context transition must retain a complete message suffix")
	}
	var prompts []uint64
	for i, record := range records {
		if isPromptRecord(record) {
			prompts = append(prompts, uint64(i)+1)
		}
	}
	first := len(prompts) - len(userMessages(retained))
	if first <= 0 || first >= len(prompts) {
		return nil, stopped("context transition has no completed interaction to archive")
	}
	return &ContextCheckpoint{Through: prompts[first-1], ActiveFrom: prompts[first], Summary: summary.Text}, nil
}
