package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func goalNote(value map[string]jsontext.Value) (string, bool) {
	status := stringValue(value["status"])
	if value["status"].Kind() != '"' {
		return "", false
	}
	budget, _ := snapshotObject(value["budget"])
	current := fmt.Sprintf("Goal %s · %d turns · %d/%d tokens · %s", status, snapshotUint(value["turns"]),
		snapshotUint(value["tokens"]), snapshotUint(budget["max_tokens"]), stringValue(value["objective"]))
	previous, _ := snapshotObject(value["previous_goal"])
	if previous["status"].Kind() == '"' {
		return fmt.Sprintf("Previous goal (%s) · %s\nNew goal:\n%s", stringValue(previous["status"]), stringValue(previous["objective"]), current), true
	}
	return current, true
}

// goalReply applies a goal state. starts is true for a request after which the
// server starts a goal turn. The client sends no prompt of its own, because it
// would race that turn.
func (a *app) goalReply(source string, starts bool) reply {
	return func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		s := a.state
		s.CommandSource = source
		defer func() { s.CommandSource = "" }()
		switch {
		case failure != "":
			s.CommandNote(failure)
		case boolValue(value["deferred"]):
			s.CommandNote("Saved. The change applies when the current turn ends.")
		case boolValue(value["cleared"]):
			s.Goal = nil
			s.GoalResumePage = false
			s.CommandNote("Goal cleared.")
		case result.Kind() == 'n':
			s.Goal = nil
			s.CommandNote("No goal is recorded.")
		default:
			note, ok := goalNote(value)
			if !ok {
				s.CommandNote("Invalid goal response.")
				return
			}
			s.Goal = result.Clone()
			s.CommandBlock(note)
			// The next turn opens a fresh page, also for a scrolled reader.
			if stringValue(value["status"]) != "active" {
				s.GoalResumePage = false
			} else if starts {
				s.GoalResumePage = true
			}
		}
	}
}

// syncGoal reads the goal of each session once, without a note.
func (a *app) syncGoal() {
	session := a.state.Session()
	if session == "" || a.goalSession == session || a.state.Busy || a.menuOpen() {
		return
	}
	a.goalSession = session
	a.request(protocol.GoalStatusCommand{}, func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		if failure == "" && a.state.Session() == session {
			a.state.Goal = nil
			if value["status"].Kind() == '"' {
				a.state.Goal = result.Clone()
			}
		}
	})
}

// listGoals reads the goal names once, when command completion first needs them.
func (a *app) listGoals() {
	if a.goalsListed {
		return
	}
	a.goalsListed = a.request(protocol.GoalListCommand{}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		if goals, ok := snapshotArray(value["goals"]); ok && failure == "" {
			a.state.GoalTemplates = goals
			a.completion.Invalidate()
		}
	})
}

type goalTemplate struct {
	name, title, objective string
	builtin                bool
}

func goalTemplates(value map[string]jsontext.Value) []goalTemplate {
	items, _ := snapshotArray(value["goals"])
	var templates []goalTemplate
	for _, raw := range items {
		goal, _ := snapshotObject(raw)
		if name := stringValue(goal["name"]); name != "" {
			templates = append(templates, goalTemplate{name, firstOf(stringValue(goal["title"]), name), stringValue(goal["objective"]), boolValue(goal["builtin"])})
		}
	}
	return templates
}

func (a *app) goalCommand(source string, words []string, usage error) error {
	s := a.state
	send := func(command protocol.Command, handle reply) error {
		if !a.request(command, handle) {
			return errRefused
		}
		return nil
	}
	changed := func(field, action string) reply {
		return a.noteReply(func(value map[string]jsontext.Value) {
			s.CommandSource = source
			defer func() { s.CommandSource = "" }()
			s.CommandNote("Goal template " + action + ": " + firstOf(stringValue(value[field]), "goal"))
		})
	}
	verb := "status"
	if len(words) > 1 {
		verb = words[1]
	}
	arguments := words[min(len(words), 2):]
	switch {
	case verb == "status" && len(arguments) == 0:
		return send(protocol.GoalStatusCommand{}, a.goalReply(source, false))
	case verb == "clear" && len(arguments) == 0:
		return send(protocol.GoalClearCommand{}, a.goalReply(source, false))
	case verb == "pause" && len(arguments) == 0:
		return send(protocol.GoalPauseCommand{}, a.goalReply(source, false))
	case verb == "resume" && len(arguments) == 0:
		return send(protocol.GoalResumeCommand{}, a.goalReply(source, true))
	case verb == "list" && len(arguments) == 0:
		return send(protocol.GoalListCommand{}, a.noteReply(func(value map[string]jsontext.Value) {
			var names []string
			for _, goal := range goalTemplates(value) {
				names = append(names, goal.name)
			}
			note := "No goal templates."
			if len(names) > 0 {
				note = "Goal templates: " + strings.Join(names, ", ")
			}
			s.CommandSource = source
			defer func() { s.CommandSource = "" }()
			s.CommandNote(note)
		}))
	case verb == "select" && len(arguments) == 0:
		return a.openMenu(protocol.GoalListCommand{}, func(value map[string]jsontext.Value) (*picker, string) {
			return a.goalMenu(goalTemplates(value)), ""
		})
	case verb == "select" && len(arguments) == 1:
		return send(protocol.GoalSelectCommand{Name: arguments[0]}, a.goalReply(source, true))
	case verb == "save" && len(arguments) == 1:
		return send(protocol.GoalSaveCommand{Name: arguments[0]}, changed("name", "saved"))
	case verb == "update" && len(arguments) > 1:
		return send(protocol.GoalUpdateCommand{Name: arguments[0], Objective: strings.Join(arguments[1:], " ")}, changed("name", "updated"))
	case verb == "delete" && len(arguments) == 1:
		return send(protocol.GoalDeleteCommand{Name: arguments[0]}, changed("deleted", "deleted"))
	case verb == "set" && len(arguments) > 0:
		return send(protocol.GoalSetCommand{Objective: strings.Join(arguments, " ")}, a.goalReply(source, true))
	}
	return usage
}

func (a *app) goalMenu(templates []goalTemplate) *picker {
	menu := &picker{kind: pickerGoals, title: fmt.Sprintf("Goals · %d templates", len(templates))}
	for _, goal := range templates {
		mark := "·"
		if goal.builtin {
			mark = "★"
		}
		menu.items = append(menu.items, pickerChoice{
			label:  mark + " " + goal.name + " · " + Sanitize(goal.title),
			detail: goal.objective, key: goal.name, locked: goal.builtin,
			command: protocol.GoalSelectCommand{Name: goal.name},
		})
	}
	return menu
}

// prefill closes the menu and puts a command in the composer for editing.
func (a *app) prefill(text, note string) {
	a.picker = nil
	a.editor.Clear()
	a.editor.RestoreDraft(text)
	a.note(note)
}

func (a *app) goalKey(key Key) bool {
	menu := a.picker
	choice, ok := menu.choice()
	switch {
	case key.IsChar(' '):
		menu.expanded = !menu.expanded
	case key.IsChar('a'):
		a.prefill("/goal save ", "Type a name for the current goal, then press Enter.")
	case key.IsChar('e') && ok && choice.locked:
		a.note("Built-in goal templates cannot be edited.")
	case key.IsChar('e') && ok:
		a.prefill("/goal update "+choice.key+" "+choice.detail, "Edit the objective text, then press Enter to save the template.")
	case key.IsChar('d') && ok && choice.locked:
		a.note("Built-in goal templates cannot be deleted.")
	case key.IsChar('d') && ok:
		a.confirm = &confirmation{prompt: "Delete the custom goal template '" + choice.key + "'?", accept: func() {
			a.picker = nil
			_ = a.goalCommand("/goal delete "+choice.key, []string{"/goal", "delete", choice.key}, nil)
		}}
	default:
		return false
	}
	return true
}

// accountLabel falls back to a short id suffix when the label has no text.
func accountLabel(account protocol.AccountSummary) string {
	if account.Label != nil {
		label := strings.Join(textLines(Sanitize(*account.Label)), "")
		if runes := []rune(label); len(runes) > 80 {
			label = string(runes[:80])
		}
		if label = strings.TrimSpace(label); label != "" {
			return label
		}
	}
	runes := []rune(account.AccountID)
	return "account …" + string(runes[max(0, len(runes)-6):])
}

func lastUsed(at *uint64, now uint64) string {
	if at == nil || *at == 0 {
		return "never"
	}
	seconds := now - min(now, *at)
	switch {
	case seconds < 60:
		return "just now"
	case seconds >= 86400:
		return strconv.FormatUint(seconds/86400, 10) + " days ago"
	case seconds >= 3600:
		return strconv.FormatUint(seconds/3600, 10) + " hours ago"
	}
	return strconv.FormatUint(seconds/60, 10) + " minutes ago"
}

// accountMenu groups accounts by provider and keeps the server order inside
// each group, which is the stored priority.
func (a *app) accountMenu(provider, focus string) *picker {
	accounts := slices.Clone(a.state.Accounts)
	menu := &picker{kind: pickerAccounts, title: "Accounts", provider: provider}
	if provider != "" {
		menu.title = firstOf(protocol.Title("auth."+provider), provider) + " accounts"
		accounts = slices.DeleteFunc(accounts, func(account protocol.AccountSummary) bool { return account.Provider != provider })
	}
	slices.SortStableFunc(accounts, func(x, y protocol.AccountSummary) int { return strings.Compare(x.Provider, y.Provider) })
	selected := -1
	now := uint64(time.Now().Unix())
	for _, account := range accounts {
		marker, kind, status := "  ", "OAuth", "ok"
		if account.Active {
			marker = "✓ "
		}
		if account.Kind == protocol.AccountAPIKey {
			kind = "API key"
		}
		switch account.Status {
		case protocol.AccountError:
			status = "error"
		case protocol.AccountQuotaExhausted:
			status = "quota"
			if account.RemainingPercent != nil {
				status = fmt.Sprintf("quota · %d%% left", *account.RemainingPercent)
			}
		}
		key := account.Provider + "\x00" + account.AccountID
		if key == focus || focus == "" && account.Active && selected < 0 {
			selected = len(menu.items)
		}
		menu.items = append(menu.items, pickerChoice{
			label:   Sanitize(marker+account.Provider+" · "+accountLabel(account)+" · "+kind+" · "+status) + " · last used " + lastUsed(account.LastUsedAt, now),
			detail:  accountLabel(account),
			key:     key,
			command: protocol.SelectAccountCommand{Provider: account.Provider, AccountID: account.AccountID},
		})
	}
	if provider != "" {
		menu.items = append(menu.items, pickerChoice{label: "+ Add account", open: func() {
			a.picker = nil
			_ = a.startLogin(provider)
		}})
	}
	menu.selected = max(selected, 0)
	return menu
}

// accountReply applies the accounts of a reply and rebuilds the menu.
func (a *app) accountReply(provider, focus string, done func(label string) string) reply {
	return func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		if failure != "" {
			a.note(failure)
			return
		}
		// The label comes from the old list, because a logout removes the row.
		label := ""
		for _, account := range a.state.Accounts {
			if account.Provider+"\x00"+account.AccountID == focus {
				label = " · " + accountLabel(account)
			}
		}
		if accounts, ok := parseAccounts(value["accounts"]); ok {
			a.state.Accounts = accounts
			a.refreshAccounts()
		}
		if done != nil {
			a.state.CommandNote(done(label))
		}
	}
}

func (a *app) accountKey(key Key) bool {
	menu := a.picker
	choice, ok := menu.choice()
	selected, isAccount := choice.command.(protocol.SelectAccountCommand)
	up, down := key.Code == KeyUp && key.Alt(), key.Code == KeyDown && key.Alt()
	switch {
	case !ok || !isAccount:
		return up || down
	case key.IsChar('x') || key.IsChar('X'):
		a.request(protocol.LogoutAccountCommand(selected),
			a.accountReply(menu.provider, choice.key, func(label string) string {
				return "Logged out: " + selected.Provider + label
			}))
	case up || down:
		delta := int8(1)
		if up {
			delta = -1
		}
		menu.focus = choice.key
		a.request(protocol.MoveAccountCommand{Provider: selected.Provider, AccountID: selected.AccountID, Delta: delta},
			a.accountReply(menu.provider, choice.key, nil))
	default:
		return false
	}
	return true
}

func (a *app) refreshAccounts() {
	menu := a.picker
	if menu == nil || menu.kind != pickerAccounts {
		return
	}
	focus := menu.focus
	if choice, ok := menu.choice(); ok && focus == "" {
		focus = choice.key
	}
	rebuilt := a.accountMenu(menu.provider, focus)
	rebuilt.filter, rebuilt.searching = menu.filter, menu.searching
	a.picker = rebuilt
}

func parseAccounts(raw jsontext.Value) ([]protocol.AccountSummary, bool) {
	var accounts []protocol.AccountSummary
	if raw.Kind() != '[' || json.Unmarshal(raw, &accounts) != nil {
		return nil, false
	}
	return accounts, true
}
