// Side completions: the /request document and the detached /btw question.

package harness

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	maxRequestReply     = 1024 * 1024
	requestInstructions = "\n\nYou are drafting a detached request document from the conversation above and the request that follows. Complete every heading in the template below, keeping every heading and its order. Ground the content in the recent conversation and the request; do not invent facts, files, commands, or outcomes. Return only the completed Markdown document. Do not wrap the whole document in a code fence.\n\nTemplate:\n"
)

// sideResult is the end of one side completion.
type sideResult struct {
	text     string // the final text of the turn
	promptID *uint64
}

// runSide brackets a side completion with the turn events and releases the turn.
func (a *Application) runSide(ctx context.Context, text string, events chan<- agent.Event, run func(string) (sideResult, error)) error {
	a.mu.RLock()
	reserved, unconfigured := a.reservedTurn != "", a.config.Provider == nil && a.config.Script == nil
	a.mu.RUnlock()
	if !reserved {
		if _, err := a.BeginTurn(); err != nil {
			return err
		}
	}
	defer func() {
		a.agent.Steering().Finish()
		a.mu.Lock()
		a.reservedTurn = ""
		a.mu.Unlock()
	}()
	var result sideResult
	err := emitApplicationEvent(events, protocol.TurnStartedEvent{})
	switch text = strings.TrimSpace(text); {
	case err != nil:
	case unconfigured:
		err = errNoModel
	case text == "" || len(text) > 262_144:
		err = errors.New("prompt must contain 1..262144 bytes")
	default:
		result, err = run(text)
	}
	status := "completed"
	if err != nil {
		a.mu.Lock()
		a.resetFallbackLocked()
		a.mu.Unlock()
		result = sideResult{}
		if unconfigured {
			result.text = NoModelSelected
		}
		if status = "failed"; ctx.Err() != nil {
			status = "cancelled"
		}
	} else if notice := a.promoteFallback(); notice != "" {
		_ = emitApplicationEvent(events, protocol.NoticeEvent{Message: notice})
	}
	_ = emitApplicationEvent(events, protocol.TurnFinishedEvent{Text: result.text, Status: status, PromptID: result.promptID})
	return err
}

// RunRequest writes one FEAT or BUG document from the recent conversation. The
// request joins no history or page; only the file and the usage are saved.
func (a *Application) RunRequest(ctx context.Context, text string, events chan<- agent.Event) error {
	ctx = models.WithConversation(ctx, a.SessionID())
	return a.runSide(ctx, text, events, func(text string) (sideResult, error) {
		var none sideResult
		a.mu.RLock()
		config, snapshot, session := a.config, a.projectSnapshot, a.session
		a.mu.RUnlock()
		kind := DetectRequestKind(text)
		system, err := SystemWithSnapshot(&config, snapshot)
		if err != nil {
			return none, err
		}
		full, err := session.History()
		if err != nil {
			return none, err
		}
		history := RecentContext(full)
		if kind == RequestBug {
			system += BugReportInstructionsFor(len(full) - len(history))
		}
		system += requestInstructions + kind.Template()
		reply, err := a.agent.SideComplete(ctx, system, history, text, session, events, "request")
		if err != nil {
			return none, err
		}
		if len(reply.Text) > maxRequestReply {
			return none, errors.New("request completion reply exceeds 1 MiB")
		}
		if ctx.Err() != nil {
			return none, errors.New("cancelled")
		}
		if strings.TrimSpace(reply.Text) == "" {
			return none, errors.New("request completion returned empty text")
		}
		body := WithVersionHeader(reply.Text)
		title := text
		if extracted := ExtractTitle(body); extracted != nil && strings.TrimSpace(*extracted) != "" {
			title = *extracted
		}
		path, err := WriteDocument(config.StateDir, kind, title, body)
		if err != nil {
			return none, err
		}
		message := "Request saved to " + path
		if err := emitApplicationEvent(events, protocol.NoticeEvent{Message: message}); err != nil {
			return none, err
		}
		return sideResult{text: message}, nil
	})
}

// sideHistory keeps the prose only. Tool calls and outputs teach a model to
// keep calling tools although the side request offers none.
func sideHistory(history []models.Message) []models.Message {
	result := []models.Message{}
	for _, message := range history {
		if message.Role == "tool" || strings.TrimSpace(message.Text) == "" && len(message.Images) == 0 {
			continue
		}
		message.ToolCalls, message.ToolCallID, message.IsError, message.ProviderData = []models.ToolCall{}, nil, false, nil
		result = append(result, message)
	}
	return result
}

// omitUnsupportedImages removes images from a local history copy when the route
// cannot carry them. It returns a notice only when the user still needs one.
func (a *Application) omitUnsupportedImages(supported bool, history []models.Message) string {
	a.mu.Lock()
	defer a.mu.Unlock()
	if supported {
		a.imagesNoticeSent = false
		return ""
	}
	omitted := 0
	for i := range history {
		omitted += len(history[i].Images)
		history[i].Images = nil
	}
	if omitted == 0 || a.imagesNoticeSent {
		return ""
	}
	a.imagesNoticeSent = true
	plural, verb := "s", "were"
	if omitted == 1 {
		plural, verb = "", "was"
	}
	return fmt.Sprintf("%d image attachment%s from earlier turns %s omitted because the selected route does not accept image input.", omitted, plural, verb)
}

// historyNotices says what the request history of a turn leaves out.
func (a *Application) historyNotices(history []models.Message) []string {
	a.mu.RLock()
	provider, manager, records := a.provider, a.context, a.session.Records()
	a.mu.RUnlock()
	var notices []string
	if notice := a.omitUnsupportedImages(provider.SupportsImages(), history); notice != "" {
		notices = append(notices, notice)
	}
	for i := len(records) - 1; i >= 0; i-- {
		kind := recordKind(records[i])
		if kind == "usage" || kind == "context_checkpoint" {
			break
		}
		if kind == "context_checkpoint_reset" {
			manager.UseFullContextOnce()
			return append(notices, "Invalid context checkpoint ignored. Continuing in a new interaction with the original conversation; completed tools will not be replayed.")
		}
	}
	return notices
}

// RunBtw answers one side question in this detached session. It changes no
// model history of another session.
func (a *Application) RunBtw(ctx context.Context, text string, events chan<- agent.Event) error {
	ctx = models.WithConversation(ctx, a.SessionID())
	return a.runSide(ctx, text, events, func(text string) (sideResult, error) {
		var none sideResult
		a.mu.RLock()
		config, session, provider := a.config, a.session, a.provider
		a.mu.RUnlock()
		full, err := session.History()
		if err != nil {
			return none, err
		}
		history := sideHistory(append(slices.Clip(full), session.DetachedMessages()...))
		if notice := a.omitUnsupportedImages(provider.SupportsImages(), history); notice != "" {
			if err := emitApplicationEvent(events, protocol.NoticeEvent{Message: notice}); err != nil {
				return none, err
			}
		}
		prompt, skills := ExpandMentionsWithHistory(&config, text, history)
		for _, skill := range skills {
			if err := emitApplicationEvent(events, protocol.SkillEvent{Name: skill.Name, Content: skill.Text}); err != nil {
				return none, err
			}
		}
		if err := session.Append(mustJSON(map[string]any{"type": "btw_pending", "prompt": prompt})); err != nil {
			return none, err
		}
		pages := IndexPagesWithArchive(session.Records(), session.Archive())
		if len(pages) == 0 {
			return none, errors.New("detached page was not indexed")
		}
		page := pages[len(pages)-1]
		if err := emitApplicationEvent(events, agent.BtwSavedEvent{PromptID: page.PromptID, Index: page.Index, Total: uint(len(pages))}); err != nil {
			return none, err
		}
		reply, err := a.agent.SideComplete(ctx, SideSystem(&config), history, prompt, session, events, "btw")
		if err != nil {
			return none, err
		}
		if len(reply.Text) > maxBtwReply {
			return none, errors.New("side completion reply exceeds 1 MiB")
		}
		if err := session.Append(mustJSON(map[string]any{"type": "btw_message", "prompt": prompt, "reply": reply.Text})); err != nil {
			return none, err
		}
		return sideResult{text: reply.Text, promptID: &page.PromptID}, nil
	})
}

// SeedContext copies the conversation up to its last answer into this session.
func (a *Application) SeedContext(messages []models.Message) error {
	answered := 0
	for i, message := range messages {
		if message.Role == "assistant" && len(message.ToolCalls) == 0 {
			answered = i + 1
		}
	}
	a.mu.RLock()
	session := a.session
	a.mu.RUnlock()
	for _, message := range messages[:answered] {
		if err := session.Append(mustJSON(map[string]any{"type": "message", "message": message})); err != nil {
			return err
		}
	}
	return nil
}

// LiveMessages is the restored context of a session, also while a turn writes it.
func LiveMessages(stateDir, session string) ([]models.Message, error) {
	records, archive, err := ReadLiveLite(stateDir, session)
	if err != nil {
		return nil, err
	}
	return RestoreWithArchive(records, archive)
}
