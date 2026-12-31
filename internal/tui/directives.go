package tui

import (
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

// accept routes a draft to a command or a prompt. A nil error consumes it.
func (a *app) accept(text, trimmed string) error {
	// Only a literal first-character bang invokes the shell.
	if command, ok := strings.CutPrefix(text, "!"); ok {
		return a.command("/exec " + command)
	}
	// A known command with an extra slash runs instead of escaping.
	if collapsed, ok := collapsedLeadingCommand(text); ok {
		text, trimmed = collapsed, strings.TrimSpace(collapsed)
	}
	if strings.HasPrefix(trimmed, "//") {
		return a.sendPrompt(unescapeDoubleSlash(text), text)
	}
	words := strings.Fields(trimmed)
	first := CommandSpecFor(words[0])
	// The arguments of a detached command and of /session stay literal.
	if startsWithDetachedCommand(text) || first != nil && first.Kind == CommandKindSession && len(words) > 1 {
		return a.command(trimmed)
	}
	if first != nil && requiresSoloPrompt(first.Kind) {
		for _, word := range words[1:] {
			if word == "/btw" || word == "/request" {
				return fmt.Errorf("%s must be sent alone; the prompt was retained", word)
			}
		}
	}
	// A closing /btw turns the whole message into a side question.
	if question, ok := trailingBtwQuestion(trimmed); ok {
		return a.command(question)
	}
	if command, draft, ok := InlineCommand(text); ok {
		if err := a.command(command); err != nil {
			return err
		}
		if spec := CommandSpecFor(command); spec.Kind != CommandKindClear && a.replacement == "" {
			a.replacement = draft
		}
		return nil
	}
	if parsed := ParseTrailingCommands(text); len(parsed.Directives) > 0 {
		return a.directives(parsed, text)
	}
	if name, ok := soloSkillName(trimmed); ok && !slices.ContainsFunc(a.state.Skills, func(s SkillSpec) bool { return s.Name == name }) {
		return errors.New(UnknownSkillError(name, a.state))
	}
	if !hasSkillToken(trimmed) && strings.HasPrefix(trimmed, "/") {
		switch {
		case first != nil:
			return a.command(trimmed)
		case len(words) == 1 && trimmed == "/":
			return errors.New(bareSlashError())
		case len(words) == 1 && commandLike(words[0]):
			return errors.New(UnknownCommandError(words[0], a.state))
		}
	}
	return a.sendPrompt(text, text)
}

// sendPrompt sends prompt text. A detached page continues its side context.
func (a *app) sendPrompt(prompt, draft string) error {
	if session := a.state.pager().ViewDetached; session != nil {
		if a.state.DetachedTurn != nil {
			return errors.New("wait for the detached answer to finish")
		}
		if len(a.attachments) > 0 {
			return errors.New("detached pages do not carry attachments; clear them or open a prompt page first")
		}
		if !a.request(protocol.BtwCommand{Text: prompt, Session: copyStringPointer(session)}, a.turnReply(draft)) {
			return errRefused
		}
		if !a.state.Busy {
			a.state.ContinuingDetached(time.Now())
		}
		return nil
	}
	// Steering is text only, so the images wait for the next turn.
	var images []string
	steering := a.state.Busy && !a.queueMode
	if !steering {
		images = a.attachments
	}
	if !a.prompt(prompt, images) {
		return errRefused
	}
	if !steering {
		a.attachments = nil
		// The images left with the prompt, so no marker returns.
		if strings.HasPrefix(a.replacement, "[Image ") {
			a.replacement = ""
		}
	}
	return nil
}

// directives runs the commands around a prompt, then sends what is left of it.
func (a *app) directives(parsed ParsedInput, draft string) error {
	prompt := parsed.Prompt
	specs := make([]*CommandSpec, len(parsed.Directives))
	for index, directive := range parsed.Directives {
		spec := CommandSpecFor(strings.Fields(directive)[0])
		specs[index] = spec
		if prompt == "" || spec == nil {
			continue
		}
		if requiresSoloPrompt(spec.Kind) || spec.Kind == CommandKindSession && len(strings.Fields(directive)) > 1 {
			return fmt.Errorf("%s must be sent alone; the prompt was retained", spec.Name)
		}
	}
	var replacement *string
	clear := false
	before := a.requested
	sendMode := a.queueMode
	queueMode := sendMode
	for index, directive := range parsed.Directives {
		spec := specs[index]
		if spec == nil {
			continue
		}
		words := strings.Fields(directive)
		switch spec.Kind {
		case CommandKindClear:
			if len(words) != 1 {
				return errors.New("Usage: " + spec.Usage)
			}
			clear, replacement, prompt = true, nil, ""
		case CommandKindFs:
			path := strings.TrimSpace(strings.TrimPrefix(directive, spec.Name))
			FsDirective(path, spec.Usage, a.state, &prompt, &replacement)
		case CommandKindSendQueue, CommandKindSendSteer:
			if len(words) > 1 || strings.TrimSpace(prompt) == "" {
				if err := a.command(directive); err != nil {
					return err
				}
				sendMode, queueMode = a.queueMode, a.queueMode
			} else {
				queueMode = spec.Kind == CommandKindSendQueue
			}
		case CommandKindAdhd, CommandKindHelp, CommandKindProfiling, CommandKindHotkeys,
			CommandKindSession, CommandKindStats, CommandKindAttach:
			if err := a.command(directive); err != nil {
				return err
			}
		default:
			// A bare interactive directive is a normal command.
			if prompt == "" {
				if err := a.command(directive); err != nil {
					return err
				}
			}
		}
	}
	switch {
	case clear:
		return nil
	case a.requested != before && a.replies[a.requested] != nil:
		if strings.TrimSpace(prompt) != "" {
			a.sendAfter(a.requested, prompt)
		}
		return nil
	case replacement != nil:
		a.replacement = *replacement
		return nil
	case strings.TrimSpace(prompt) == "":
		return nil
	}
	a.queueMode = queueMode
	defer func() { a.queueMode = sendMode }()
	return a.sendPrompt(prompt, draft)
}

// sendAfter sends a prompt when the request of a directive succeeds. A failed
// request returns the prompt to the composer.
func (a *app) sendAfter(id, prompt string) {
	handle := a.replies[id]
	a.replies[id] = func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		handle(value, result, failure)
		if failure == "" && a.sendPrompt(prompt, prompt) == nil {
			return
		}
		if strings.TrimSpace(a.editor.ExpandedText()) == "" {
			a.editor.RestoreDraft(prompt)
		}
	}
}
