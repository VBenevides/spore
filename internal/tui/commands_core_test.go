package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"
	"time"
)

func TestCommandTablesMatchAdvertisedDispatch(t *testing.T) {
	if len(CommandSpecs) != 36 || len(Commands) != 36 || len(CommandKinds) != 35 {
		t.Fatal(len(CommandSpecs), len(Commands), len(CommandKinds))
	}
	seenNames := map[string]bool{}
	seenKinds := map[CommandKind]bool{}
	seenAliases := map[string]bool{}
	for _, spec := range CommandSpecs {
		if spec.Context != CommandContextChat || spec.Name == "" || spec.Usage == "" || spec.Description == "" {
			t.Fatal("incomplete spec", spec)
		}
		if !commandLike(spec.Name) || seenNames[spec.Name] {
			t.Fatal("bad command name", spec.Name)
		}
		seenNames[spec.Name] = true
		if seenKinds[spec.Kind] {
			t.Fatal("duplicate kind", spec.Kind)
		}
		seenKinds[spec.Kind] = true
		for _, alias := range spec.Aliases {
			if seenAliases[alias] || CommandSpecFor(alias) == nil || CommandSpecFor(alias).Kind != spec.Kind {
				t.Fatal("bad alias", alias)
			}
			seenAliases[alias] = true
		}
	}
	for _, kind := range CommandKinds {
		if kind == CommandKindStats {
			t.Fatal("Stats should be omitted from dispatch list")
		}
		if !seenKinds[kind] {
			t.Fatal("dispatch kind missing from specs", kind)
		}
	}
	if len(seenKinds) != 36 {
		t.Fatal("spec kinds", len(seenKinds))
	}
	if spec := CommandSpecFor("/models"); spec == nil || spec.Kind != CommandKindModel || spec.Name != "/model" {
		t.Fatal("alias lookup", spec)
	}
	if CommandSpecFor("/unknown") != nil || CommandSpecFor("/Models") != nil {
		t.Fatal("unknown spec resolved")
	}
	if len(CommandsIn(CommandContextPicker)) != 0 || len(CommandsIn(CommandContextChat)) != len(CommandSpecs) {
		t.Fatal("context filtering")
	}
	help := CommandHelpText(CommandContextChat)
	for _, spec := range CommandSpecs {
		if !strings.Contains(help, spec.Usage) || !strings.Contains(help, spec.Description) {
			t.Fatal("help missing spec", spec.Name)
		}
		for _, alias := range spec.Aliases {
			if !strings.Contains(help, alias) {
				t.Fatal("help missing alias", alias)
			}
		}
	}
	if !strings.HasSuffix(help, "Prompt syntax: /skill:NAME applies a skill.") || !strings.HasPrefix(help, "Commands:\n") {
		t.Fatal("help framing", help[:40])
	}
	if empty := CommandHelpText(CommandContextPicker); !strings.Contains(empty, "Commands:\n\n\nPrompt syntax") {
		t.Fatal("empty help", empty)
	}

	if len(Hotkeys) != 34 {
		t.Fatal("hotkey table size", len(Hotkeys))
	}
	text := HotkeysText()
	if !strings.HasPrefix(text, "Keys:\n") || len(strings.Split(text, "\n")) != 35 {
		t.Fatal("hotkeys framing")
	}
	for _, spec := range Hotkeys {
		line := "  " + spec.Context + " · " + spec.Keys + ": " + spec.Action
		if !strings.Contains(text, line) {
			t.Fatal("hotkey missing", spec)
		}
	}
}

func TestCommandSuggestionsCompletionAndErrors(t *testing.T) {
	suggestions := FilterSuggestions(" /mo ", CommandContextChat)
	if len(suggestions) != 2 || suggestions[0] != "/model" || suggestions[1] != "/mode" {
		t.Fatal("alias suggestion", suggestions)
	}
	h := FilterSuggestions("/h", CommandContextChat)
	if len(h) != 2 || h[0] != "/help" || h[1] != "/hotkeys" {
		t.Fatal("prefix suggestions", h)
	}
	if got := FilterSuggestions("/h", CommandContextPicker); len(got) != 0 {
		t.Fatal("picker context suggestions", got)
	}
	if all := FilterSuggestions("", CommandContextChat); len(all) != len(CommandSpecs) || all[0] != "/new" || all[len(all)-1] != "/request" {
		t.Fatal("full suggestion order", len(all), all[0], all[len(all)-1])
	}

	for _, item := range []struct{ input, expected string }{
		{"/he", "/help "},
		{"/hot", "/hotkeys "},
		{"/models", ""},
		{"/", ""},
		{"/unknown", ""},
		{"/clear", "/clear "},
	} {
		got, ok := TabCompletion(item.input)
		if got != item.expected || ok != (item.expected != "") {
			t.Fatal("tab completion", item.input, got, ok)
		}
	}
	if !hasSkillToken("hello /skill:bug-analysis") || hasSkillToken("/skill:") || hasSkillToken("") {
		t.Fatal("skill token detection")
	}
	if name, ok := soloSkillName(" /skill:bug-analysis "); !ok || name != "bug-analysis" {
		t.Fatal("solo skill", name, ok)
	}
	for _, text := range []string{"/skill:bug more", "/skill:bad/slash", "/skill:" + strings.Repeat("a", 65), "/skill:bug!"} {
		if _, ok := soloSkillName(text); ok {
			t.Fatal("invalid solo skill", text)
		}
	}

	state := &ClientState{Skills: []SkillSpec{
		{Name: "bug-analysis"}, {Name: "bug-fix"}, {Name: "bug-other"},
	}}
	errText := UnknownCommandError("/ag", state)
	if !strings.Contains(errText, "Unknown command /ag.") || !strings.Contains(errText, "Did you mean /agents?") || !strings.Contains(errText, "Use //ag to send") {
		t.Fatal("unknown command suggestion", errText)
	}
	errText = UnknownCommandError("/mo", state)
	if !strings.Contains(errText, "Did you mean /model or /mode?") {
		t.Fatal("two alias/prefix suggestions", errText)
	}
	errText = UnknownCommandError("/h", state)
	if !strings.Contains(errText, "Did you mean /help or /hotkeys?") {
		t.Fatal("two command suggestions", errText)
	}
	errText = UnknownCommandError("/zz", state)
	if !strings.Contains(errText, "Unknown command /zz. Type /help") || strings.Contains(errText, "Did you mean") {
		t.Fatal("no command suggestion", errText)
	}
	errText = UnknownCommandError("/bug", state)
	if !strings.Contains(errText, "Did you mean /skill:bug-analysis or /skill:bug-fix?") {
		t.Fatal("skill suggestion", errText)
	}
	state.Skills = []SkillSpec{{Name: "bug"}}
	errText = UnknownCommandError("/bu", state)
	if !strings.Contains(errText, "Did you mean /skill:bug?") {
		t.Fatal("single skill suggestion", errText)
	}
	if bareSlashError() != "A bare / names no command. Type /help to list commands." {
		t.Fatal("bare slash")
	}
	errText = UnknownSkillError("bug", &ClientState{Skills: []SkillSpec{{Name: "bug-one"}, {Name: "bug-two"}, {Name: "bug-three"}}})
	if !strings.Contains(errText, "Unknown skill /skill:bug.") || !strings.Contains(errText, "Did you mean /skill:bug-one or /skill:bug-two?") {
		t.Fatal("unknown skill", errText)
	}
	errText = UnknownSkillError("zz", state)
	if !strings.Contains(errText, "Unknown skill /skill:zz. Press Tab") {
		t.Fatal("unknown skill no suggestion", errText)
	}
}

func TestCommandParsingDirectivesAndQuoting(t *testing.T) {
	for _, item := range []struct {
		text, prompt string
		directives   []string
	}{
		{"Fix bug /clear", "Fix bug", []string{"/clear"}},
		{"Fix bug /fs /tmp/x /help", "Fix bug", []string{"/fs /tmp/x", "/help"}},
		{"Fix /fs", "Fix", []string{"/fs"}},
		{"Fix /fs /tmp/my file?", "Fix", []string{"/fs /tmp/my file?"}},
		{"hello\n/clear\n/help", "hello", []string{"/clear", "/help"}},
		{"/clear", "", []string{"/clear"}},
		{"/clear /help", "", []string{"/clear /help"}},
		{"/send-queue", "", []string{"/send-queue"}},
		{"/send-queue always", "", []string{"/send-queue always"}},
		{"hello /send-queue", "hello /send-queue", nil},
		{"hello\n/send-queue", "hello\n/send-queue", nil},
		{"hello\n//send-queue", "hello", []string{"/send-queue"}},
		{"hello //send-queue", "hello", []string{"/send-queue"}},
		{"//clear", "", []string{"/clear"}},
		{"  line1\n  line2\n/help", "  line1\n  line2", []string{"/help"}},
		{" \n\t\nfoo\n/help", "foo", []string{"/help"}},
		{"foo\n\n/help\n", "foo", []string{"/help"}},
		{"//clear rest", "//clear rest", nil},
		{"hello /clear /fs /tmp/a /help tail", "hello /clear /fs /tmp/a /help tail", nil},
		{"one /fs\n/help", "one", []string{"/fs", "/help"}},
		{"hello\n/fs /tmp/x\n/clear", "hello", []string{"/fs /tmp/x", "/clear"}},
	} {
		parsed := ParseTrailingCommands(item.text)
		if parsed.Prompt != item.prompt || strings.Join(parsed.Directives, "|") != strings.Join(item.directives, "|") {
			t.Fatal("parse", item.text, parsed)
		}
	}
	if got, ok := collapsedLeadingCommand("//clear rest"); !ok || got != "/clear rest" {
		t.Fatal("collapsed leading", got, ok)
	}
	if got, ok := collapsedLeadingCommand("//models x"); !ok || got != "/models x" {
		t.Fatal("collapsed alias", got, ok)
	}
	if got, ok := collapsedLeadingCommand(" //models x"); !ok || got != " /models x" {
		t.Fatal("collapsed alias preserves leading space", got, ok)
	}
	for _, text := range []string{"/clear x", "//unknown", "x //help"} {
		if _, ok := collapsedLeadingCommand(text); ok {
			t.Fatal("unexpected collapsed command", text)
		}
	}
	if got, ok := trailingBtwQuestion("what changed  /btw  "); !ok || got != "/btw what changed" {
		t.Fatal("trailing btw", got, ok)
	}
	if got, ok := trailingBtwQuestion("what //btw"); !ok || got != "/btw what" {
		t.Fatal("trailing collapsed btw", got, ok)
	}
	for _, text := range []string{"/btw what", "what /btw now", " /btw ", ""} {
		if _, ok := trailingBtwQuestion(text); ok {
			t.Fatal("unexpected trailing btw", text)
		}
	}
	for _, item := range []struct {
		text, command, draft string
	}{
		{"hello //clear world", "/clear", "hello world"},
		{"hello //clear   ", "/clear", "hello"},
		{"a //help b //clear", "/help", "a b //clear"},
		{"hello //fs /tmp/x", "/fs", "hello /tmp/x"},
		{"prefix//clear", "", ""},
		{"/clear //clear", "", ""},
		{"hello /clear", "", ""},
		{"hello //send-queue", "", ""},
	} {
		command, draft, ok := InlineCommand(item.text)
		if command != item.command || draft != item.draft || ok != (item.command != "") {
			t.Fatal("inline", item.text, command, draft, ok)
		}
	}
	for _, text := range []string{"/btw x", "/btw", " /request\nfoo", "/exec", "  /exec ls", "/request"} {
		if !startsWithDetachedCommand(text) {
			t.Fatal("detached start", text)
		}
	}
	for _, text := range []string{"/btwx y", "/requested", "x /btw", ""} {
		if startsWithDetachedCommand(text) {
			t.Fatal("unexpected detached start", text)
		}
	}
	for _, item := range []struct{ path, quoted string }{
		{"/tmp/a", "/tmp/a"},
		{"/tmp/a b", "\"/tmp/a b\""},
		{"a\\b c", "\"a\\\\b c\""},
		{"a\"b", "a\"b"},
		{"a\" b", "\"a\\\" b\""},
		{"a\tb", "\"a\tb\""},
	} {
		if got := quotePath(item.path); got != item.quoted {
			t.Fatal("quote", item.path, got)
		}
	}

	state := &ClientState{}
	prompt := "existing"
	var replacement *string
	FsDirective("", "/fs [PATH]", state, &prompt, &replacement)
	if replacement != nil || len(state.View.Entries) != 0 || state.CommandNoteText == nil || *state.CommandNoteText != "Usage: /fs [PATH]" {
		t.Fatal("empty fs directive", replacement, state.CommandNoteText, state.View.Entries)
	}
	FsDirective("/tmp/a b", "/fs [PATH]", state, &prompt, &replacement)
	if prompt != "existing\n\"/tmp/a b\"" || replacement != nil {
		t.Fatal("append fs", prompt, replacement)
	}
	empty := "  "
	FsDirective("/tmp/a b", "/fs [PATH]", state, &empty, &replacement)
	if replacement == nil || *replacement != "\"/tmp/a b\"" {
		t.Fatal("replace fs", replacement)
	}
}

func TestParseSkillsSnapshotBoundedAndSanitized(t *testing.T) {
	raw := jsontext.Value(`{"version":1,"state":{"session":"s","skills":[
		{"name":"bug-analysis","description":"Find\nbugs\tfast\u001b[31m","model_invocable":true},
		{"name":"unsafe/name","description":"drop"},
		{"name":" space name ","description":"drop"},
		{"name":"ctrl\u001b","description":"drop"},
		{"name":"` + strings.Repeat("a", 65) + `","description":"drop"},
		{"name":"long-desc","description":"` + strings.Repeat("x", 257) + `"},
		{"description":"missing name"},
		{"name":"fine","description":"ok","model_invocable":"yes"}
	]}}`)
	now := timeForTest()
	var state ClientState
	if err := state.AcceptResult(raw, now); err != nil {
		t.Fatal(err)
	}
	if len(state.Skills) != 2 {
		t.Fatal(state.Skills)
	}
	if state.Skills[0].Name != "bug-analysis" || state.Skills[0].ModelInvocable != true || state.Skills[0].Description != "Find bugs fast[31m" {
		t.Fatal("first skill", state.Skills[0])
	}
	if state.Skills[1].Name != "fine" || state.Skills[1].ModelInvocable {
		t.Fatal("second skill", state.Skills[1])
	}
	// Description controls map to spaces.
	var mapRaw map[string]jsontext.Value
	if err := json.Unmarshal(jsontext.Value(`{"skills":[{"name":"one","description":"a\nb\tc\u001b"}]}`), &mapRaw); err != nil {
		t.Fatal(err)
	}
	skills := ParseSkills(mapRaw)
	if len(skills) != 1 || skills[0].Description != "a b c" {
		t.Fatal("description control mapping", skills)
	}
	// The parser stops after 128 valid entries.
	var many []string
	for i := 0; i < 140; i++ {
		many = append(many, `{"name":"s`+string(rune('a'+i%26))+`","description":""}`)
	}
	if err := json.Unmarshal(jsontext.Value(`{"skills":[`+strings.Join(many, ",")+`]}`), &mapRaw); err != nil {
		t.Fatal(err)
	}
	if got := ParseSkills(mapRaw); len(got) != MaxSkills {
		t.Fatal("skill cap", len(got))
	}
}

func timeForTest() (value time.Time) { return time.Unix(1, 0) }
