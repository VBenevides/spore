package tui

import (
	"context"
	"slices"
	"strings"
	"testing"
	"unicode/utf8"

	"encoding/json/jsontext"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

func wantNote(t *testing.T, a *app, want string) {
	t.Helper()
	if got := lastNote(a); got != want {
		t.Fatalf("note %q, want %q", got, want)
	}
}

func TestAttachNotes(t *testing.T) {
	a, sender, _, _ := attachApp(t)
	a.enter("/attach assets/plot one.png")
	wantNote(t, a, "Attachment pending: assets/plot one.png (1 of 8).")
	a.editor.Clear()
	if err := a.attach("assets/plot one.png"); err != nil {
		t.Fatal(err)
	}
	wantNote(t, a, "Attachment is already pending.")
	if len(a.attachments) != 1 {
		t.Fatal(a.attachments)
	}
	a.enter("/attach")
	wantNote(t, a, "Cleared 1 pending attachment(s).")
	if len(a.attachments) != 0 || len(sender.commands) != 0 {
		t.Fatal(a.attachments, sender.commands)
	}
}

func TestCommandReplyNotes(t *testing.T) {
	a, sender := readyApp(t)
	for _, step := range []struct{ input, reply, want string }{
		{"/compact", `"result":{"accepted":true}`, "Compaction started."},
		{"/compact", `"result":{"compacted":true,"through":4}`, "Context compacted through page 4."},
		{"/compact", `"result":{"accepted":false,"compacted":false}`, "Nothing to compact: no older interaction."},
		{"/compact", `"result":{"compacted":true,"projected":true}`, "Context compacted."},
		{"/storage clean", `"result":{}`, "Storage clean: nothing to remove."},
		{"/storage clean", `"result":{"sessions_deleted":2,"live_skipped":1,"shell_entries_deleted":3,"tools_pruned":4,"bytes_freed":2048,"errors":0}`,
			"Storage clean: 2 KiB freed · 2 session(s) · 3 scratch dir(s) · 4 archived output(s) · kept 1 live"},
		{"/api-proxy status", `"result":{"enabled":true,"host":"127.0.0.1","port":9001}`, "API proxy running on 127.0.0.1:9001. Esc closes status."},
		{"/api-proxy status", `"result":{"enabled":false,"host":"127.0.0.1","port":9001}`, "API proxy stopped. Esc closes status."},
	} {
		a.state.ManualCompaction = false
		a.enter(step.input)
		a.respond(t, sender, step.reply)
		if got := lastNote(a); got != step.want {
			t.Fatalf("%s: %q, want %q", step.input, got, step.want)
		}
	}
}

func menuLabels(t *testing.T, a *app) []string {
	t.Helper()
	if a.picker == nil {
		t.Fatal(a.text())
	}
	var labels []string
	for _, index := range a.picker.visible() {
		labels = append(labels, a.picker.items[index].label)
	}
	return labels
}

func TestLoginMenus(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/login")
	if got := menuLabels(t, a); !slices.Equal(got, []string{"Subscription", "API Keys"}) {
		t.Fatal(got)
	}
	a.press(tcell.KeyUp, 0)
	if a.picker.selected != 1 {
		t.Fatal("up did not wrap")
	}
	a.press(tcell.KeyDown, 0)
	if a.picker.selected != 0 {
		t.Fatal("down did not wrap")
	}
	a.press(tcell.KeyEnter, 0)
	want := []string{"Codex · ChatGPT subscription", "Claude · subscription", "Command Code · subscription", "opencode-go · Go subscription (OAuth)"}
	if got := menuLabels(t, a); !slices.Equal(got, want) {
		t.Fatal(got)
	}
	a.press(tcell.KeyEsc, 0)
	a.press(tcell.KeyDown, 0)
	a.press(tcell.KeyEnter, 0)
	want = []string{"OpenAI · API key (API billing)", "OpenAI-compatible Endpoint · API key (optional)", "Anthropic · API key (API billing)", "Command Code · API key", "opencode · API key", "opencode-go · API key"}
	if got := menuLabels(t, a); !slices.Equal(got, want) {
		t.Fatal(got)
	}
	// The first Escape leaves the search, the second the provider list.
	a.typeText("/x")
	a.press(tcell.KeyEsc, 0)
	if got := menuLabels(t, a); !slices.Equal(got, want) {
		t.Fatal(got)
	}
	a.typeText("/opencode-go")
	if got := menuLabels(t, a); len(got) != 1 {
		t.Fatal(got)
	}
	a.press(tcell.KeyEsc, 0)
	a.press(tcell.KeyEsc, 0)
	a.press(tcell.KeyEsc, 0)
	if a.picker != nil || len(sender.commands) != 0 {
		t.Fatal(sender.commands)
	}
	a.enter("/login opencode-go")
	if sender.last() != (protocol.LoginCommand{Provider: "opencode-go"}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"provider":"opencode-go","method":"device","url":"https://console.test/device","user_code":"CODE-1234","expires_in":300}`)
	if a.login == nil || a.login.userCode != "CODE-1234" || !strings.Contains(a.text(), "CODE-1234") {
		t.Fatal(a.text())
	}
}

func TestResumeRowAndModelSearch(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/resume")
	a.respond(t, sender, `"result":{"sessions":[{"id":"saved","workspace":"/work/app","path":"~/Projects/app","label":"Fix tests","preview":"Fix tests","last_message_local":"2026-12-07 18:03:05","messages":7,"pages":3,"current":true}]}`)
	row := menuLabels(t, a)[0]
	for _, want := range []string{"2026-12-07 18:03:05", "Fix tests", "3 pages", "7 msgs", "current"} {
		if !strings.Contains(row, want) || !strings.HasPrefix(row, "2026-12-07") {
			t.Fatal(want, row)
		}
	}
	a.press(tcell.KeyEsc, 0)
	a.enter("/model")
	a.respond(t, sender, `"result":{"models":[{"provider":"codex","id":"one","label":"Codex one"},{"provider":"claude","id":"two","label":"Claude two"},{"provider":"claude","id":"three","label":"Claude three"}]}`)
	a.typeText("/l")
	if got := menuLabels(t, a); len(got) != 2 {
		t.Fatal(got)
	}
	a.typeText("aude two")
	if got := menuLabels(t, a); len(got) != 1 {
		t.Fatal(got)
	}
	a.press(tcell.KeyEsc, 0)
	if got := menuLabels(t, a); len(got) != 3 {
		t.Fatal(got)
	}
}

func TestEveryCommandAndAliasDispatches(t *testing.T) {
	inputs := []string{}
	for _, spec := range CommandSpecs {
		input := spec.Name
		switch spec.Kind {
		case CommandKindBtw, CommandKindRequest, CommandKindExec:
			input += " sample"
		case CommandKindSendQueue, CommandKindSendSteer:
			input += " always"
		}
		inputs = append(inputs, input)
		inputs = append(inputs, spec.Aliases...)
	}
	for _, input := range inputs {
		a, _ := readyApp(t)
		a.state.Capabilities["exec"] = true
		a.state.Snapshot["reasoning_efforts"] = jsontext.Value(`["low","high"]`)
		a.settingsAsked = true
		a.enter(input)
		note := notices(a)
		if strings.Contains(note, "Unknown command") || strings.Contains(note, "not available in this") || strings.Contains(note, errNotPorted.Error()) {
			t.Fatal(input, note)
		}
	}
}

func TestHotkeysTextListsEveryBinding(t *testing.T) {
	full := HotkeysText()
	if !strings.Contains(full, "Ctrl+D") || utf8.RuneCountInString(full) > 4096 {
		t.Fatal(full)
	}
	for _, spec := range Hotkeys {
		if !strings.Contains(full, spec.Keys) || !strings.Contains(full, spec.Action) {
			t.Fatal(spec)
		}
	}
}

func TestProfileNoteShowsNewestThree(t *testing.T) {
	entries := []jsontext.Value{
		jsontext.Value(`{"lax":"pass","mode":"lax","command":"one"}`),
		jsontext.Value(`{"lax":"ask","mode":"lax","command":"two  words"}`),
		jsontext.Value(`{"lax":"block","command":"three"}`),
		jsontext.Value(`{"lax":"pass","mode":"strict","command":"` + strings.Repeat("x", 60) + `"}`),
	}
	want := "approval profile: 4 commands · lax pass/ask/block 2/1/1 · file /p · [strict pass] " +
		strings.Repeat("x", 39) + "… · [? block] three · [lax ask] two words"
	if got := profileNote(entries, "/p"); got != want {
		t.Fatal(got)
	}
}

func TestFallbackSelection(t *testing.T) {
	a, sender := readyApp(t)
	a.state.Snapshot["fallback"] = jsontext.Value(`"claude/two"`)
	a.enter("/model")
	a.respond(t, sender, `"result":{"models":[{"provider":"codex","id":"one","label":"Codex one"},{"provider":"claude","id":"two","label":"Claude two"}]}`)
	if screen := a.text(); !strings.Contains(screen, "fallback") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyCtrlF, tcell.ModCtrl)
	first, ok := sender.last().(protocol.SetFallbackCommand)
	if !ok || first.Route == nil {
		t.Fatal(sender.commands)
	}
	a.press(tcell.KeyDown, 0)
	a.press(tcell.KeyCtrlF, tcell.ModCtrl)
	second, ok := sender.last().(protocol.SetFallbackCommand)
	if !ok || second.Route == nil || *second.Route == *first.Route {
		t.Fatal(sender.commands)
	}
	count := len(sender.commands)
	a.typeText("/")
	a.press(tcell.KeyCtrlF, tcell.ModCtrl)
	if len(sender.commands) != count {
		t.Fatal("a search selected a fallback", sender.last())
	}
}

func TestSessionSummaryOmitsSecrets(t *testing.T) {
	a, sender := readyApp(t)
	for key, value := range map[string]string{
		"session": `"session-1"`, "workspace": `"/work/project"`, "provider": `"codex"`, "model": `"gpt-test"`, "mode": `"plan"`,
		"page_count": `3`, "history_entries": `2`, "context_limit": `4096`, "raw_history_bytes": `128`,
		"endpoint": `"https://user:password@example.test/private"`, "script": `"rm -rf /private"`, "credential": `"credential-secret"`,
		"api_key": `"sk-live-secret"`, "token": `"token-secret"`, "auth": `{"api_key":"auth-secret"}`,
	} {
		a.state.Snapshot[key] = jsontext.Value(value)
	}
	a.state.InputTokens, a.state.OutputTokens = 11, 22
	a.enter("/session")
	note := a.state.View.Entries[len(a.state.View.Entries)-1].Text
	for _, want := range []string{"Session: session-1", "Workspace: /work/project", "PLAN · codex/gpt-test · pages 3 · history 2", "Tokens: in 11 · out 22"} {
		if !strings.Contains(note, want) {
			t.Fatal(want, note)
		}
	}
	for _, secret := range []string{"password", "example.test", "rm -rf", "credential-secret", "sk-live-secret", "token-secret", "auth-secret"} {
		if strings.Contains(note, secret) {
			t.Fatal(secret, note)
		}
	}
	if len(sender.commands) != 0 {
		t.Fatal(sender.commands)
	}
}

func TestCommandCodeLoginOpensOnlyItsStudioPage(t *testing.T) {
	for _, test := range []struct {
		provider, url string
		opens         bool
	}{
		{"commandcode", "https://commandcode.ai/studio", true},
		{"commandcode", "https://evil.example/x", false},
		{"openai", "https://commandcode.ai/studio", false},
	} {
		a, sender := readyApp(t)
		var opened []string
		a.desktop = func(_ context.Context, _ string, _ string, args ...string) error {
			opened = append(opened, args...)
			return nil
		}
		a.posted = make(chan func(), 1)
		a.enter("/login " + test.provider)
		a.respond(t, sender, `"result":{"provider":"`+test.provider+`","method":"api_key","url":"`+test.url+`","automatic":false}`)
		if a.login == nil || (a.login.url != "") != test.opens {
			t.Fatal(test, a.text())
		}
		if test.opens {
			(<-a.posted)()
			if !slices.Equal(opened, []string{test.url}) || !strings.Contains(a.text(), "Paste the API key") {
				t.Fatal(opened, a.text())
			}
		}
		if !test.opens && len(a.posted) != 0 {
			t.Fatal("a page opened", test)
		}
	}
}

func TestApprovalProfileCommand(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/approval-policy profile")
	if sender.last() != (protocol.ApprovalProfileCommand{}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"entries":[{"mode":"off","lax":"pass","strict":"pass","command":"pwd"},{"mode":"off","lax":"ask","strict":"ask","command":"npm test"}],"path":"/state/approval-profile.jsonl"}`)
	note := lastNote(a)
	for _, want := range []string{"2 commands", "lax pass/ask/block 1/1/0", "/state/approval-profile.jsonl", "[off ask] npm test"} {
		if !strings.Contains(note, want) {
			t.Fatal(want, note)
		}
	}
}

func TestModeAdhdAndPolicyNotes(t *testing.T) {
	a, sender := readyApp(t)
	delete(a.state.Snapshot, "mode")
	for _, step := range []struct{ input, want string }{{"/mode", "Tool mode: unknown"}, {"/adhd status", "ADHD OFF"}} {
		a.enter(step.input)
		wantNote(t, a, step.want)
	}
	a.state.Snapshot["mode"], a.state.Snapshot["adhd"] = jsontext.Value(`"exec"`), jsontext.Value(`true`)
	for _, step := range []struct{ input, want string }{{"/mode", "Tool mode: EXEC"}, {"/adhd status", "ADHD ON"}} {
		a.enter(step.input)
		wantNote(t, a, step.want)
	}
	if len(sender.commands) != 0 {
		t.Fatal(sender.commands)
	}
	a.enter("/approval-policy strict")
	a.respond(t, sender, `"result":{"approval_policy":"strict"}`)
	wantNote(t, a, "Approval policy: strict.")
	a.enter("/approval-policy off")
	a.respond(t, sender, `"error":{"message":"read-only host inspection does not allow approval policy changes"}`)
	if stringValue(a.state.Snapshot["approval_policy"]) != "strict" || !strings.Contains(notices(a), "Read-only host inspection") {
		t.Fatal(a.text())
	}
}

func TestNoArgumentCommandsRejectExtraWords(t *testing.T) {
	for _, name := range []string{"/jobs", "/services", "/agents", "/clear", "/profiling", "/help", "/hotkeys", "/session", "/usage", "/compact"} {
		a, sender := readyApp(t)
		a.enter(name + " extra")
		if want := "Usage: " + CommandSpecFor(name).Usage; !strings.Contains(notices(a), want) {
			t.Fatal(name, notices(a))
		}
		if len(sender.commands) != 0 || a.menuOpen() || a.editor.Text() != name+" extra" {
			t.Fatal(name, sender.commands, a.editor.Text())
		}
	}
}

func TestRunningTurnAcceptsAndRefusesCommands(t *testing.T) {
	refused := "Cancel or finish the active turn"
	for _, group := range []struct {
		refused bool
		inputs  []string
	}{
		{false, []string{"/help", "/hotkeys", "/session", "/goal status", "/usage", "/jobs", "/tree", "/storage", "/fs assets", "/attach a.png",
			"/clear", "/sandbox", "/sandbox status", "/mode act", "/adhd", "/approval-policy strict", "/delegate on"}},
		{true, []string{"/new", "/resume", "/compact", "/thinking medium", "/sandbox bubblewrap", "/sandbox default"}},
	} {
		for _, input := range group.inputs {
			a, sender := readyApp(t)
			a.state.Busy, a.settingsAsked = true, true
			a.enter(input)
			if got := strings.Contains(notices(a), refused); got != group.refused || group.refused && len(sender.commands) != 0 {
				t.Fatal(input, notices(a), sender.commands)
			}
		}
	}
}

func TestStatsReportRows(t *testing.T) {
	report := func(rows string) string {
		a, sender := readyApp(t)
		a.enter("/stats")
		if a.menuOpen() {
			t.Fatal("stats opened a window before the reply")
		}
		a.respond(t, sender, `"result":{"server":{"pid":11},"parent":{"pid":22,"rss_kib":102400},"journal_bytes":1024,"records":10,"pages":3`+rows+`}`)
		if a.help == nil || !strings.Contains(a.help.text, "Spore memory") || !strings.Contains(notices(a), "Memory: server") {
			t.Fatal(a.text())
		}
		return a.help.text
	}
	for _, rows := range []string{`,"records_rss_bytes":1024`, `,"rss_bytes":0,"peak_rss_bytes":0,"records_rss_bytes":0`} {
		block := report(rows)
		if strings.Contains(block, "peak resident size") || strings.Contains(block, "% of RSS") || strings.Contains(block, "NaN") {
			t.Fatal(block)
		}
	}
	if block := report(`,"peak_rss_bytes":2048`); !strings.Contains(block, "- peak resident size: 2 KiB") {
		t.Fatal(block)
	}
	if block := report(`,"rss_bytes":1024,"records_rss_bytes":4096`); !strings.Contains(block, "- resident growth at load: 4 KiB · 100% of RSS") {
		t.Fatal(block)
	}
}

func TestAgentPanelClickOpensDetail(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/agents")
	a.respond(t, sender, `"result":{"agents":[{"session_id":"s1","id":"a1","task":"inspect","status":"running","started_at":1,"finished_at":0,"output":"","output_truncated":false,"error":null}]}`)
	a.draw()
	for y := range a.ops.hits {
		a.panelMouse(tcell.ButtonNone, true, a.ops.area.X, y)
		break
	}
	if sender.last() != (protocol.AgentDetailCommand{Session: "s1", Agent: "a1"}) {
		t.Fatal(sender.commands)
	}
}

func TestAddModelProviderListAndGoalTemplate(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/model")
	a.respond(t, sender, `"result":{"models":[{"provider":"codex","id":"one","label":"Codex one"}]}`)
	a.typeText("+")
	want := []string{"Codex · subscription", "Claude · subscription", "OpenAI · API billing", "OpenAI-compatible Endpoint", "Anthropic · API billing", "Command Code · API key", "Command Code · subscription", "opencode", "opencode-go"}
	if got := menuLabels(t, a); !slices.Equal(got, want) {
		t.Fatalf("%q", got)
	}
	a.typeText("/anthropic")
	if got := menuLabels(t, a); len(got) != 1 {
		t.Fatal(got)
	}
	a, sender = readyApp(t)
	a.enter("/goal select")
	a.respond(t, sender, goalList)
	a.typeText("a")
	if a.editor.Text() != "/goal save " || a.picker != nil {
		t.Fatal(a.editor.Text())
	}
}

func TestAttachMarkersFollowNewImagesOnly(t *testing.T) {
	a, _, _, _ := attachApp(t)
	for _, step := range []struct{ input, draft string }{{"/attach first.png", "[Image 1] "}, {"/attach second.png", "[Image 2] "}, {"/attach first.png", ""}} {
		a.enter(step.input)
		if a.editor.Text() != step.draft {
			t.Fatal(step.input, a.editor.Text())
		}
	}
	if !slices.Equal(a.attachments, []string{"first.png", "second.png"}) {
		t.Fatal(a.attachments)
	}
}

// Each row is an input, the request that it sends, and a part of the notice
// that refuses it.
func TestCommandInputTable(t *testing.T) {
	on := true
	backends := map[string]protocol.Command{}
	for _, name := range []string{"none", "bubblewrap", "docker", "podman"} {
		backends["/sandbox "+name] = protocol.SetSandboxCommand{Backend: &name}
	}
	sends := map[string]protocol.Command{
		"/goal": protocol.GoalStatusCommand{}, "/goal status": protocol.GoalStatusCommand{}, "/goal resume": protocol.GoalResumeCommand{},
		"/goal clear": protocol.GoalClearCommand{}, "/goal set fix the build": protocol.GoalSetCommand{Objective: "fix the build"},
		"/goal list": protocol.GoalListCommand{}, "/goal save ship": protocol.GoalSaveCommand{Name: "ship"},
		"/goal select quality": protocol.GoalSelectCommand{Name: "quality"}, "/goal delete ship": protocol.GoalDeleteCommand{Name: "ship"},
		"/goal update ship ship the docs":   protocol.GoalUpdateCommand{Name: "ship", Objective: "ship the docs"},
		"/delegate on":                      protocol.SetDelegationCommand{Enabled: &on},
		"/sandbox status":                   protocol.SetSandboxCommand{},
		"/approval-policy status":           protocol.SetApprovalPolicyCommand{},
		"/adhd off":                         protocol.SetAdhdCommand{},
		"/adhd on":                          protocol.SetAdhdCommand{Enabled: true},
		"/resume saved":                     protocol.ResumeCommand{Session: "saved"},
		"/model claude custom-model":        protocol.SelectModelCommand{Provider: "claude", Model: "custom-model"},
		"/deny x":                           protocol.PromptCommand{Text: "/deny x"},
		"/hello there":                      protocol.PromptCommand{Text: "/hello there"},
		"/job now":                          protocol.PromptCommand{Text: "/job now"},
		"/request:foo":                      protocol.PromptCommand{Text: "/request:foo"},
		"/btw:foo":                          protocol.PromptCommand{Text: "/btw:foo"},
		"question /request":                 protocol.PromptCommand{Text: "question /request"},
		"/skill:format-comm now":            protocol.PromptCommand{Text: "/skill:format-comm now"},
		"/skill:format-commit":              protocol.PromptCommand{Text: "/skill:format-commit"},
		"  /btw   spaced \n question  ":     protocol.BtwCommand{Text: "spaced \n question"},
		"/btw /model":                       protocol.BtwCommand{Text: "/model"},
		"/btw a /request b":                 protocol.BtwCommand{Text: "a /request b"},
		"/btw /skill:foo question":          protocol.BtwCommand{Text: "/skill:foo question"},
		"question /btw":                     protocol.BtwCommand{Text: "question"},
		"  /request   spaced \n question  ": protocol.RequestCommand{Text: "spaced \n question"},
		"/request /model":                   protocol.RequestCommand{Text: "/model"},
		"/request a /btw b":                 protocol.RequestCommand{Text: "a /btw b"},
		"/request /skill:foo question":      protocol.RequestCommand{Text: "/skill:foo question"},
	}
	for input, command := range backends {
		sends[input] = command
	}
	for input, want := range sends {
		a, sender := readyApp(t)
		a.settingsAsked = true
		a.state.Skills = []SkillSpec{{Name: "format-commit"}}
		a.enter(input)
		var first protocol.Command
		if len(sender.commands) != 0 {
			first = sender.commands[0]
		}
		if deref(first) != deref(want) {
			t.Errorf("%q sent %s, notes %q", input, deref(first), a.state.Notes)
		}
	}
	busyRequest := "Cancel or finish the active turn before using /request."
	for _, test := range []struct {
		input, want string
		busy        bool
	}{
		{"/model a b c", "", false}, {"/state", "Unknown command /state", false}, {"/storage nope", "", false},
		{"/adhd maybe", "", false}, {"/delegate maybe", "", false}, {"/approval-policy yolo", "", false},
		{"/approval-policy off extra", "", false}, {"/approval-policy status extra", "", false}, {"/mode active", "", false},
		{"/goal set", "", false}, {"/sandbox yolo", "", false}, {"/sandbox none extra", "", false},
		{"/", "A bare / names no command", false}, {"  /  ", "A bare / names no command", false}, {"/\n", "A bare / names no command", false},
		{"/job", "Unknown command /job", false}, {"/format", "Did you mean /skill:format-commit?", false},
		{"/skill:format-comm", "Unknown skill /skill:format-comm", false}, {"/quit", "Unknown command /quit", false},
		{"/btw", "Enter a message after /btw.", false}, {"  /btw   ", "Enter a message after /btw.", false}, {"//btw", "Enter a message after /btw.", false},
		{"/request", "Enter a message after /request.", false}, {"//request", "Enter a message after /request.", false},
		{"/request question", busyRequest, true}, {"/request", busyRequest, true},
		{"/model /btw", "/btw must be sent alone", false}, {"/settings /request", "/request must be sent alone", false},
	} {
		a, sender := readyApp(t)
		a.state.Skills = []SkillSpec{{Name: "format-commit"}}
		a.state.Busy = test.busy
		a.enter(test.input)
		if len(sender.commands) != 0 || len(a.state.Notes) == 0 || !strings.Contains(notices(a), test.want) {
			t.Errorf("%q sent %v, notes %q", test.input, sender.commands, a.state.Notes)
		}
	}
}

func TestStatsReportHasEveryMemoryLine(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/stats")
	a.respond(t, sender, `"result":{"server":{"pid":11},"parent":{"pid":22,"rss_kib":102400},"journal_bytes":40894464,"records":27014,"retained_bytes":42991616,"in_memory_bytes":83886080,"records_rss_bytes":88080384,"cache_rss_bytes":88080384,"peak_rss_bytes":480247808,"heap_in_use":104857600,"heap_free":209715200,"message_bytes":17240000,"reasoning_bytes":1870000,"tool_bytes":16220000,"usage_bytes":940000,"checkpoint_bytes":3800000,"other_bytes":1250000,"rss_bytes":409104384,"pages":243}`)
	for _, want := range []string{"spore-server: pid 11 · 390.", "spore-tui: pid 22 · 100.0 MB", "journal on disk: 39.0 MB · 27014 records",
		"parsed records: at least 80.0 MB in memory · 41.0 MB serialized", "  - messages: 16.4 MB", "  - tool output: 15.5 MB",
		"  - context checkpoints: 3.6 MB", "- runtime, allocator, and free pages: ", "  - live heap: 100.0 MB",
		"  - free heap kept by the allocator: 200.0 MB", "- resident growth at load: 84.0 MB", "- display cache copy: 84.0 MB", "- peak resident size: ", "pages: 243"} {
		if !strings.Contains(a.help.text, want) {
			t.Fatal(want, a.help.text)
		}
	}
	for _, want := range []string{"Memory: server 390 MiB (80.0 MB records)", "39.0 MB / 27014 records"} {
		if !strings.Contains(notices(a), want) {
			t.Fatal(want, notices(a))
		}
	}
}

func TestTabCompletionKeyFormAndRunningCompaction(t *testing.T) {
	for input, want := range map[string]string{"/bt": "/btw ", "/btw": "/btw ", "/compact": "/compact ", "/": "", "/nope": ""} {
		if got, ok := TabCompletion(input); got != want || ok != (want != "") {
			t.Fatal(input, got, ok)
		}
	}
	for prefix, want := range map[string]string{"/at": "/attach", "/ag": "/agents", "/b": "/btw", "/req": "/request", "/zzz": ""} {
		got := FilterSuggestions(prefix, CommandContextChat)
		if want == "" && len(got) != 0 || want != "" && !slices.Contains(got, want) {
			t.Fatal(prefix, got)
		}
	}
	a, sender := readyApp(t)
	a.enter("/login openai")
	a.respond(t, sender, `"result":{"provider":"openai","method":"api_key"}`)
	if screen := a.text(); !strings.Contains(screen, "API key") || !strings.Contains(screen, "API billing") {
		t.Fatal(screen)
	}
	a, sender = readyApp(t)
	a.enter("/compact")
	if a.menuOpen() {
		t.Fatal("compaction hid the chat")
	}
	a.enter("/compact")
	if len(sender.commands) != 1 {
		t.Fatal(sender.commands)
	}
}
