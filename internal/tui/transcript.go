package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// Entry is presentation-only; none of these local blocks is model context.
type Entry struct {
	Role   string
	Text   string
	Turn   *string
	ToolID string
	Images []string
	// Sealed entries keep text from before a tool call. Only the current
	// segment reads the live transcript, starting at textOffset.
	sealed     bool
	textOffset int
}

func (e Entry) onTurn(turn string) bool { return e.Turn != nil && *e.Turn == turn }

// TranscriptView owns the live transcript independently of the selected durable
// page. The client state must route detached-turn events to their own view and
// check wire sequences before calling Apply. Metadata/status belongs to state.
type TranscriptView struct {
	Entries    []Entry
	Transcript protocol.Transcript
	// thinking holds the text of the reasoning entry that grows.
	thinking protocol.GrowingText
	tools    map[string]string
}

func (v *TranscriptView) Push(role, text string) {
	v.Entries = append(v.Entries, Entry{Role: role, Text: text})
}
func (v *TranscriptView) Submitted(text string, images []string) {
	*v = TranscriptView{Entries: []Entry{{Role: "user", Text: text, Images: slices.Clone(images)}}}
}
func (v *TranscriptView) EntryText(entry Entry) string {
	if !entry.sealed && (entry.Role == "assistant" || entry.Role == "error") && entry.Turn != nil {
		if text, ok := v.Transcript.Text(*entry.Turn); ok {
			return text[min(entry.textOffset, len(text)):]
		}
	}
	return entry.Text
}
func (v *TranscriptView) answerLast(turn string) *Entry {
	for i, entry := range v.Entries {
		if !entry.sealed && entry.onTurn(turn) && (entry.Role == "assistant" || entry.Role == "error") {
			if i+1 < len(v.Entries) {
				v.Entries = slices.Delete(v.Entries, i, i+1)
				v.Entries = append(v.Entries, entry)
			}
			return &v.Entries[len(v.Entries)-1]
		}
	}
	text, _ := v.Transcript.Text(turn)
	v.Entries = append(v.Entries, Entry{Role: "assistant", Turn: &turn, textOffset: len(text)})
	return &v.Entries[len(v.Entries)-1]
}

func (v *TranscriptView) sealAnswer(turn string) {
	for i := range v.Entries {
		entry := &v.Entries[i]
		if !entry.sealed && entry.onTurn(turn) && entry.Role == "assistant" {
			entry.Text = strings.Clone(v.EntryText(*entry))
			entry.sealed = true
		}
	}
	v.Entries = slices.DeleteFunc(v.Entries, func(entry Entry) bool {
		return entry.sealed && entry.onTurn(turn) && entry.Role == "assistant" && entry.Text == ""
	})
}
func (v *TranscriptView) Discard(turn string, textBytes, reasoningBytes uint) {
	v.Transcript.Discard(turn, textBytes)
	text, _ := v.Transcript.Text(turn)
	for i := range v.Entries {
		entry := &v.Entries[i]
		if !entry.sealed && entry.onTurn(turn) {
			entry.textOffset = min(entry.textOffset, len(text))
		}
	}
	for i := len(v.Entries) - 1; i >= 0 && reasoningBytes > 0; i-- {
		entry := &v.Entries[i]
		if entry.Role != "thinking" || !entry.onTurn(turn) {
			continue
		}
		removed := min(reasoningBytes, uint(len(entry.Text)))
		keep := len(entry.Text) - int(removed)
		for keep > 0 && keep < len(entry.Text) && !utf8.RuneStart(entry.Text[keep]) {
			keep--
		}
		reasoningBytes -= min(reasoningBytes, uint(len(entry.Text)-keep))
		if keep == 0 || len(entry.Text) > 64*1024 && keep < len(entry.Text)/4 {
			entry.Text = strings.Clone(entry.Text[:keep])
		} else {
			entry.Text = entry.Text[:keep]
		}
	}
	v.Entries = slices.DeleteFunc(v.Entries, func(entry Entry) bool { return entry.Role == "thinking" && entry.onTurn(turn) && entry.Text == "" })
}

// Finish keeps an explicit failure diagnostic even when the provider only sent
// a partial draft. The final text replaces that draft in both views.
func (v *TranscriptView) Finish(turn, text, status string) string {
	if v.Transcript.Finished(turn) {
		return text
	}
	if status == "failed" && strings.TrimSpace(text) == "" {
		text = "Interaction failed without a diagnostic from the server."
	}
	entry := v.answerLast(turn)
	entry.textOffset = 0
	entry.Text = text
	if status == "failed" {
		entry.Role = "error"
	}
	v.Transcript.Finish(turn, text)
	return text
}
func (v *TranscriptView) trackTool(id, name string) {
	if v.tools == nil {
		v.tools = map[string]string{}
	}
	if _, ok := v.tools[id]; !ok && len(v.tools) >= 128 {
		oldest := ""
		first := true
		for key := range v.tools {
			if first || key < oldest {
				oldest = key
				first = false
			}
		}
		delete(v.tools, oldest)
	}
	v.tools[id] = name
}
func (v *TranscriptView) toolStarted(kind protocol.ToolStartedEvent) {
	v.trackTool(kind.ID, kind.Name)
	text, ok := protocol.ToolPreview(kind.Name, kind.Arguments)
	if !ok {
		if kind.Name == "delegate" {
			text = protocol.DelegateCall(kind.Arguments)
		} else {
			text = kind.Name + protocol.ToolDetail(kind.Name, kind.Arguments) + " · running"
			if input := protocol.ShownInput(kind.Name, kind.Arguments); input != "" {
				text += "\n" + input
			}
		}
	}
	role := "tool"
	if kind.Name == "exec" {
		role = "exec"
	}
	v.Entries = append(v.Entries, Entry{Role: role, Text: text, ToolID: kind.ID})
}
func (v *TranscriptView) toolFinished(kind protocol.ToolFinishedEvent) {
	name, tracked := v.tools[kind.ID]
	delete(v.tools, kind.ID)
	if !kind.IsError && (!tracked || name == "resources" || name == "discover_resources") {
		if skill, ok := loadedSkill(kind.Output); ok {
			for i := range v.Entries {
				if v.Entries[i].ToolID == kind.ID {
					v.Entries[i].Role = "skill"
					v.Entries[i].Text = skill
					return
				}
			}
			v.Entries = append(v.Entries, Entry{Role: "skill", Text: skill, ToolID: kind.ID})
			return
		}
	}
	for i := range v.Entries {
		entry := &v.Entries[i]
		if entry.ToolID != kind.ID {
			continue
		}
		status := "completed"
		if kind.IsError {
			status = "failed"
		}
		if name == "edit" || name == "write" {
			entry.Text = strings.Replace(entry.Text, " · running", " · "+status, 1)
			if kind.IsError {
				entry.Text = protocol.AppendErrorOutput(entry.Text, kind.Output)
				entry.Role = "error"
			} else if name == "edit" {
				if ranges, ok := protocol.MatchRanges(kind.Output); ok {
					entry.Text = protocol.NumberPreview(entry.Text, ranges)
				}
			}
			return
		}
		first, rest, _ := strings.Cut(entry.Text, "\n")
		first = strings.TrimSuffix(first, " · running")
		output := kind.Output
		if !kind.IsError {
			if readable, ok := protocol.ReadableOutput(name, output); ok {
				output = readable
			}
		}
		entry.Text = first + " · " + status + "\n"
		if rest != "" {
			entry.Text += rest + "\n"
		}
		if strings.TrimSpace(output) != "" {
			entry.Text += protocol.OutputLabel
		}
		entry.Text += output
		if !kind.IsError {
			entry.Images = protocol.ScreenshotPreview(name, kind.Output)
		}
		if kind.IsError && entry.Role != "exec" {
			entry.Role = "error"
		}
		return
	}
}

// Apply reports whether this transcript layer owns the event. It deliberately
// does not consume exec-shell events (which are reader-local), pages or state.
func (v *TranscriptView) Apply(turn string, kind protocol.EventKind) bool {
	switch kind := kind.(type) {
	case protocol.TurnStartedEvent:
		v.Entries = append(v.Entries, Entry{Role: "assistant", Turn: &turn})
	case protocol.TextDeltaEvent:
		if kind.Text != "" && !v.Transcript.Finished(turn) {
			v.answerLast(turn)
			v.Transcript.Delta(turn, kind.Text)
		}
	case protocol.ReasoningDeltaEvent:
		if len(v.Entries) > 0 && v.Entries[len(v.Entries)-1].Role == "thinking" && v.Entries[len(v.Entries)-1].onTurn(turn) {
			last := &v.Entries[len(v.Entries)-1]
			last.Text = v.thinking.Append(last.Text, kind.Text)
		} else {
			v.Entries = append(v.Entries, Entry{Role: "thinking", Text: kind.Text, Turn: &turn})
		}
	case protocol.ResponseDiscardedEvent:
		v.Discard(turn, kind.TextBytes, kind.ReasoningBytes)
	case protocol.TurnFinishedEvent:
		v.Finish(turn, kind.Text, kind.Status)
	case protocol.PromptWithdrawnEvent:
		for i := len(v.Entries) - 1; i >= 0; i-- {
			if v.Entries[i].Role == "user" {
				v.Entries = v.Entries[:i]
				break
			}
		}
		v.Entries = slices.DeleteFunc(v.Entries, func(entry Entry) bool { return entry.onTurn(turn) })
	case protocol.ToolStartedEvent:
		v.sealAnswer(turn)
		v.toolStarted(kind)
	case protocol.ToolFinishedEvent:
		v.toolFinished(kind)
	case protocol.SkillEvent:
		v.Push("skill", kind.Name+"\n"+kind.Content)
	case protocol.ErrorEvent:
		v.Push("error", sentence(kind.Message))
	default:
		return false
	}
	return true
}
func loadedSkill(output string) (string, bool) {
	if len(output) == 0 || len(output) > 24000 {
		return "", false
	}
	var object map[string]jsontext.Value
	if json.Unmarshal([]byte(output), &object) != nil {
		return "", false
	}
	str := func(name string) (string, bool) {
		var s string
		if object[name].Kind() != '"' || json.Unmarshal(object[name], &s) != nil {
			return "", false
		}
		return s, true
	}
	kind, ok := str("kind")
	if !ok || kind != "skill" {
		return "", false
	}
	name, ok := str("name")
	if !ok {
		return "", false
	}
	name = strings.TrimSpace(strings.Map(func(c rune) rune {
		if unicode.IsControl(c) {
			return -1
		}
		return c
	}, name))
	if name == "" || utf8.RuneCountInString(name) > 64 {
		return "", false
	}
	text, ok := str("text")
	if !ok || text == "" || utf8.RuneCountInString(text) > 16000 {
		return "", false
	}
	if _, exists := object["invocation"]; exists {
		invocation, ok := str("invocation")
		if !ok || invocation != "model" && invocation != "manual" {
			return "", false
		}
	}
	text = Sanitize(text)
	if text == "" {
		return "", false
	}
	return name + "\n" + text, true
}
