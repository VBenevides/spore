package tui

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/gdamore/tcell/v2"
)

func completionEditor(text string) *Editor {
	var editor Editor
	for _, character := range text {
		editor.Insert(character)
	}
	return &editor
}

func completionEditorAt(text string, cursor int) *Editor {
	editor := completionEditor(text)
	for step := cursor; step < utf8.RuneCountInString(text); step++ {
		editor.Left(false)
	}
	return editor
}

func completionSkillsSample() []SkillSpec {
	return []SkillSpec{
		{Name: "bug-analysis", Description: "Triage a bug report", ModelInvocable: true},
		{Name: "manual-only", Description: "Run by hand"},
		{Name: "deploy", Description: "Ship the app", ModelInvocable: true},
	}
}

func completionOpened(text string) (*Completion, *Editor) {
	return completionOpenedWith(text, nil)
}

func completionOpenedWith(text string, skills []SkillSpec) (*Completion, *Editor) {
	editor := completionEditor(text)
	completion := &Completion{}
	completion.Refresh(editor, true, skills)
	return completion, editor
}

func completionOpenedAt(text string, cursor int, skills []SkillSpec) (*Completion, *Editor) {
	editor := completionEditorAt(text, cursor)
	completion := &Completion{}
	completion.Refresh(editor, true, skills)
	return completion, editor
}

func completionOpenedHome(text string, workspace, home *string) (*Completion, *Editor) {
	editor := completionEditor(text)
	completion := &Completion{}
	completion.RefreshWithHome(editor, true, nil, workspace, home)
	return completion, editor
}

func completionLabels(completion *Completion) []string {
	labels := make([]string, len(completion.Matches))
	for index, item := range completion.Matches {
		labels[index] = item.Label
	}
	return labels
}

func completionWorkspace(t *testing.T) string {
	t.Helper()
	root := t.TempDir()
	workspace := filepath.Join(root, "workspace")
	for _, directory := range []string{"src", "docs", "space dir"} {
		if err := os.MkdirAll(filepath.Join(workspace, directory), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	files := map[string]string{
		"README.md":           "readme",
		"src/main.rs":         "fn main() {}",
		"src/lib.rs":          "pub fn lib() {}",
		"docs/guide.md":       "guide",
		"space file.txt":      "spaced",
		"quoted \"name\".txt": "quoted",
	}
	for name, content := range files {
		path := filepath.Join(workspace, name)
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return workspace
}

func completionRenderRow(t *testing.T, completion *Completion, width, height int) []string {
	t.Helper()
	screen := tcell.NewSimulationScreen("UTF-8")
	if err := screen.Init(); err != nil {
		t.Fatal(err)
	}
	defer screen.Fini()
	screen.SetSize(width, height)
	canvas := Canvas{screen}
	DrawCompletion(canvas, completion, Rect{0, 0, width, height}, false)
	rows := make([]string, height)
	for y := 0; y < height; y++ {
		var row strings.Builder
		for x := 0; x < width; x++ {
			text, _, _ := screen.Get(x, y)
			if text == "" {
				text = " "
			}
			row.WriteString(text)
		}
		rows[y] = row.String()
	}
	return rows
}

func TestCompletionOpensFiltersAndRanksCommandsAndSkills(t *testing.T) {
	completion, _ := completionOpened("/")
	if !completion.IsOpen() || completion.Trigger != TriggerCombined || completion.Query != "" || completion.Selected != 0 {
		t.Fatal("slash state", completion)
	}
	if len(completion.Matches) != len(CommandsIn(CommandContextChat)) || completion.Matches[0].Label != "new" || completion.Matches[0].Insert != "/new" {
		t.Fatal("slash matches", completion.Matches[:1], len(completion.Matches))
	}
	for _, expected := range []string{"accounts", "settings", "help", "hotkeys", "mode", "session", "usage"} {
		found := false
		for _, item := range completion.Matches {
			if item.Label == expected {
				found = true
				break
			}
		}
		if !found {
			t.Fatal("missing command", expected)
		}
	}

	completion, _ = completionOpened("/mod")
	if completion.Query != "mod" || len(completion.Matches) == 0 || completion.Matches[0].Label != "model" {
		t.Fatal("prefix filter", completion.Query, completionLabels(completion))
	}
	count := 0
	for _, item := range completion.Matches {
		if item.Label == "model" {
			count++
		}
	}
	if count != 1 {
		t.Fatal("duplicate model alias", count)
	}
	for query, expected := range map[string]string{"mod": "model", "set": "settings", "attach": "attach"} {
		ranked := RankCompletion(query, TriggerCombined, nil)
		if len(ranked) == 0 || ranked[0].Label != expected {
			t.Fatal("rank", query, ranked)
		}
	}

	skills := []SkillSpec{
		{Name: "module-extra", Description: "mod"},
		{Name: "todo-mod", Description: "mod"},
		{Name: "other", Description: "mod in the description"},
	}
	for _, prefix := range []string{"/", "//", "draft //"} {
		for _, query := range []string{"mod", "MOD"} {
			completion, _ := completionOpenedWith(prefix+query, skills)
			names := completionLabels(completion)
			if len(names) < 2 || names[0] != "model" || names[1] != "mode" {
				t.Fatal("literal prefix rank", prefix+query, names)
			}
			if prefix == "/" {
				indexes := map[string]int{}
				for index, name := range names {
					indexes[name] = index
				}
				if indexes["skill:module-extra"] >= indexes["skill:todo-mod"] || indexes["skill:todo-mod"] >= indexes["skill:other"] {
					t.Fatal("skill rank", prefix+query, names)
				}
			} else {
				for _, item := range completion.Matches {
					if item.IsSkill {
						t.Fatal("skills in command-only completion", prefix+query, item)
					}
				}
			}
		}
	}

	exactSkills := []SkillSpec{{Name: "review-extra", Description: "Review more"}, {Name: "review", Description: "Review"}, {Name: "todo-review", Description: "Review a TODO"}}
	for _, input := range []string{"/review", "/skill:review", "draft /review", "draft /skill:review", "/REVIEW"} {
		completion, _ := completionOpenedWith(input, exactSkills)
		names := completionLabels(completion)
		if len(names) == 0 || names[0] != "skill:review" {
			t.Fatal("exact skill rank", input, names)
		}
	}

	aliasSkills := []SkillSpec{{Name: "keys-helper", Description: "Keyboard help"}, {Name: "status-helper", Description: "Status"}}
	for _, item := range []struct{ query, expected string }{{"keys", "hotkeys"}, {"KEYS", "hotkeys"}, {"status", "session"}, {"ke", "hotkeys"}} {
		for _, prefix := range []string{"/", "//", "draft //"} {
			completion, _ := completionOpenedWith(prefix+item.query, aliasSkills)
			if len(completion.Matches) == 0 || completion.Matches[0].Label != item.expected {
				t.Fatal("alias rank", prefix+item.query, completionLabels(completion))
			}
		}
	}

	tie := []SkillSpec{{Name: "mode-extra", Description: "More modes"}, {Name: "model", Description: "Model skill"}}
	completion, _ = completionOpenedWith("/mode", tie)
	if completion.Matches[0].Label != "mode" {
		t.Fatal("mode tie", completionLabels(completion))
	}
	completion, _ = completionOpenedWith("/model", tie)
	if completion.Matches[0].Label != "model" || completion.Matches[1].Label != "skill:model" {
		t.Fatal("model tie", completionLabels(completion))
	}
	completion, _ = completionOpenedWith("/mod", []SkillSpec{{Name: "mod", Description: "Exact skill name"}})
	if completion.Matches[0].Label != "skill:mod" || completion.Matches[1].Label != "model" {
		t.Fatal("exact skill vs command", completionLabels(completion))
	}

	wordSkill := []SkillSpec{{Name: "todo-solver", Description: "plan the TODO list and solve it"}}
	ranked := RankCompletion("solver", TriggerCombined, wordSkill)
	if len(ranked) == 0 || ranked[0].Label != "skill:todo-solver" {
		t.Fatal("word match rank", ranked)
	}
	ranked = RankCompletion("queue", TriggerCombined, wordSkill)
	if len(ranked) == 0 || ranked[0].Label != "send-queue" {
		t.Fatal("command word rank", ranked)
	}
}

func TestCompletionNavigationAcceptDismissAndArguments(t *testing.T) {
	completion, editor := completionOpened("/")
	length := len(completion.Matches)
	if !completion.HandleKey(NamedKey(KeyUp, 0), editor) || completion.Selected != length-1 {
		t.Fatal("up wrap", completion.Selected)
	}
	if !completion.HandleKey(NamedKey(KeyDown, 0), editor) || completion.Selected != 0 {
		t.Fatal("down wrap", completion.Selected)
	}
	if !completion.HandleKey(NamedKey(KeyUp, 0), editor) || completion.Selected != length-1 {
		t.Fatal("up wrap again", completion.Selected)
	}

	completion, editor = completionOpened("/res")
	if completion.Matches[0].Label != "resume" || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/resume " || completion.IsOpen() {
		t.Fatal("accept resume", completionLabels(completion), editor.Text(), completion.IsOpen())
	}
	completion, editor = completionOpened("/n")
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/new " {
		t.Fatal("accept new", editor.Text())
	}
	completion, editor = completionOpened("//res")
	if completion.Trigger != TriggerCommand || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "//resume " {
		t.Fatal("accept double slash", completion.Trigger, editor.Text())
	}

	completion, editor = completionOpened("/res")
	if completion.HandleKey(NamedKey(KeyEnter, 0), editor) || editor.Text() != "/res" || !completion.IsOpen() {
		t.Fatal("enter owns send", editor.Text(), completion.IsOpen())
	}
	if completion.HandleKey(NamedKey(KeyEnter, KeyModShift), editor) || !completion.IsOpen() {
		t.Fatal("shift enter")
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/resume " {
		t.Fatal("accept after enter", editor.Text())
	}

	completion, editor = completionOpened("/mod")
	if !completion.HandleKey(NamedKey(KeyEsc, 0), editor) || editor.Text() != "/mod" || completion.IsOpen() {
		t.Fatal("esc dismiss")
	}
	completion.Refresh(editor, true, nil)
	if completion.IsOpen() {
		t.Fatal("dismissal did not persist")
	}
	completion, editor = completionOpened("/foramt")
	completion.Dismiss(editor)
	completion.Refresh(editor, true, nil)
	if completion.IsOpen() {
		t.Fatal("send dismissal did not persist")
	}
	editor.Insert('x')
	completion.Refresh(editor, true, nil)
	if !completion.IsOpen() {
		t.Fatal("edit did not reopen")
	}

	completion, _ = completionOpened("/zzzz")
	if !completion.IsOpen() || completion.Trigger != TriggerCombined || len(completion.Matches) != 0 || completion.Selected != 0 {
		t.Fatal("unknown prefix empty state", completion)
	}
	if start, end := completion.VisibleWindow(); start != 0 || end != 0 {
		t.Fatal("empty window", start, end)
	}
	if completion.PopupHeight() != 2 {
		t.Fatal("empty height", completion.PopupHeight())
	}

	for _, item := range []struct {
		input    string
		expected []string
	}{
		{"/goal ", []string{"set", "select", "save", "update", "delete", "list", "status", "pause", "resume", "clear"}},
		{"/mode ", []string{"plan", "exec"}},
		{"/approval-policy ", []string{"status", "off", "lax", "strict", "profile"}},
		{"/delegate ", []string{"on", "off", "status"}},
		{"/adhd ", []string{"on", "off", "status"}},
		{"/storage ", []string{"clean"}},
		{"/session ", []string{"delete", "trash"}},
		{"/send-queue ", []string{"always"}},
		{"/send-steer ", []string{"always"}},
		{"/api-proxy ", []string{"configure", "set", "status", "log", "enable", "disable"}},
		{"/goal select ", []string{"solve", "quality", "security-analysis", "performance-analysis", "architecture-analysis", "full-analysis", "document"}},
	} {
		completion, _ := completionOpened(item.input)
		if !completion.IsOpen() || completion.Trigger != TriggerArgument || strings.Join(completionLabels(completion), "|") != strings.Join(item.expected, "|") {
			t.Fatal("argument list", item.input, completion.Trigger, completionLabels(completion))
		}
	}

	completion, editor = completionOpened("/goal sel")
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/goal select " {
		t.Fatal("accept subcommand", editor.Text())
	}
	completion.Refresh(editor, true, nil)
	if strings.Join(completionLabels(completion), "|") != "solve|quality|security-analysis|performance-analysis|architecture-analysis|full-analysis|document" {
		t.Fatal("next slot", completionLabels(completion))
	}
	editor.Insert('f')
	completion.Refresh(editor, true, nil)
	if strings.Join(completionLabels(completion), "|") != "full-analysis" {
		t.Fatal("filtered slot", completionLabels(completion))
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/goal select full-analysis " {
		t.Fatal("accept argument", editor.Text())
	}
	completion.Refresh(editor, true, nil)
	if completion.IsOpen() {
		t.Fatal("free text after argument opened")
	}

	state := &ClientState{
		GoalTemplates: []jsontext.Value{
			jsontext.Value(`{"name":"solve","builtin":true}`),
			jsontext.Value(`{"name":"custom","builtin":false}`),
		},
		Snapshot: map[string]jsontext.Value{
			"reasoning_efforts": jsontext.Value(`["none","high"]`),
		},
	}
	for _, item := range []struct {
		input    string
		expected string
	}{
		{"/goal select ", "solve|custom"},
		{"/goal update ", "custom"},
		{"/goal delete ", "custom"},
		{"/thinking ", "default|none|high|off"},
	} {
		completion := &Completion{}
		completion.RefreshForState(completionEditor(item.input), true, state)
		if strings.Join(completionLabels(completion), "|") != item.expected {
			t.Fatal("state options", item.input, completionLabels(completion))
		}
		completion.RefreshForState(completionEditor(item.input), false, state)
		if completion.IsOpen() {
			t.Fatal("covered composer stayed open", item.input)
		}
	}

	for _, text := range []string{"/goal set objective ", "/goal save new-name ", "/btw question ", "prose /mode ", "/goal select solve "} {
		completion, _ := completionOpened(text)
		if completion.IsOpen() {
			t.Fatal("free text opened options", text)
		}
	}

	completion, editor = completionOpenedAt("draft //mode ex rest", 15, nil)
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "draft //mode exec rest" || editor.BeforeCursor() != "draft //mode exec " {
		t.Fatal("argument suffix", editor.Text(), editor.BeforeCursor())
	}

	completion, editor = completionOpened("/api-proxy set compatibility")
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/api-proxy set compatibility=" {
		t.Fatal("api proxy key", editor.Text())
	}
	completion.Refresh(editor, true, nil)
	if strings.Join(completionLabels(completion), "|") != "compatibility=auto|compatibility=openai|compatibility=anthropic|compatibility=both" {
		t.Fatal("api proxy choices", completionLabels(completion))
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/api-proxy set compatibility=auto " {
		t.Fatal("api proxy choice", editor.Text())
	}
	completion.Refresh(editor, true, nil)
	for _, label := range completionLabels(completion) {
		if label == "compatibility=" {
			t.Fatal("used compatibility key stayed")
		}
	}
}

func TestCompletionTriggersAndTokenReplacement(t *testing.T) {
	skills := completionSkillsSample()
	completion, _ := completionOpenedWith("/", skills)
	firstSkill := -1
	for index, item := range completion.Matches {
		if item.IsSkill && firstSkill < 0 {
			firstSkill = index
		}
		if firstSkill >= 0 && !item.IsSkill {
			t.Fatal("skills mixed before commands")
		}
		if firstSkill < 0 && item.IsSkill {
			t.Fatal("skill before command")
		}
	}
	if firstSkill <= 0 {
		t.Fatal("missing skills", firstSkill)
	}
	var bug CompletionItem
	for _, item := range completion.Matches {
		if item.Label == "skill:bug-analysis" {
			bug = item
		}
	}
	if bug.Insert != "/skill:bug-analysis" || bug.Kind != CompletionKindSkill {
		t.Fatal("skill item", bug)
	}
	completion, _ = completionOpenedWith("/sk", skills)
	skillCount := 0
	for _, item := range completion.Matches {
		if item.IsSkill {
			skillCount++
		}
	}
	if skillCount != len(skills) {
		t.Fatal("skill haystack prefix", skillCount)
	}

	completion, _ = completionOpenedWith("//", skills)
	if completion.Trigger != TriggerCommand || len(completion.Matches) != len(CommandsIn(CommandContextChat)) || completion.Matches[0].Insert != "//new" {
		t.Fatal("double slash", completion.Trigger, completion.Matches[0])
	}
	for _, item := range completion.Matches {
		if item.IsSkill {
			t.Fatal("skill in command completion", item)
		}
	}
	completion, editor := completionOpenedWith("//mo", skills)
	if completion.Matches[0].Label != "model" || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "//model " {
		t.Fatal("double slash accept", editor.Text())
	}

	completion, _ = completionOpenedWith("/mode", nil)
	if completion.Matches[0].Label != "mode" || !strings.HasPrefix(completion.Matches[0].Insert, "/mode") {
		t.Fatal("exact command prefix", completion.Matches[0])
	}
	foundModelLater := false
	for index, item := range completion.Matches {
		if item.Label == "model" && index > 0 {
			foundModelLater = true
		}
	}
	if !foundModelLater {
		t.Fatal("longer command missing")
	}

	completion, editor = completionOpenedWith("hello /", skills)
	if completion.Trigger != TriggerSkill || len(completion.Matches) != len(skills) || completion.Matches[0].Label != "skill:bug-analysis" || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "hello /skill:bug-analysis " {
		t.Fatal("mid text skills", completion.Trigger, completionLabels(completion), editor.Text())
	}
	completion, editor = completionOpenedWith("hello //mo", skills)
	if completion.Trigger != TriggerCommand || completion.Matches[0].Label != "model" || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "hello //model " {
		t.Fatal("mid text commands", completion.Trigger, completionLabels(completion), editor.Text())
	}

	completion, _ = completionOpenedAt("//model", 1, skills)
	if !completion.IsOpen() || completion.Trigger != TriggerCombined || completion.Query != "" {
		t.Fatal("between slashes start", completion)
	}
	completion, _ = completionOpenedAt("hello //model", 7, skills)
	if completion.Trigger != TriggerSkill || completion.Query != "" {
		t.Fatal("between slashes mid", completion)
	}
	completion, _ = completionOpenedWith("hello /model", []SkillSpec{{Name: "bug-analysis", Description: "Triage"}})
	if completion.Trigger != TriggerSkill || completion.IsOpen() || len(completion.Matches) != 0 {
		t.Fatal("unmatched skill stayed open", completion)
	}
	for _, text := range []string{"hello/", "http://", "see http://", "path/to"} {
		completion, _ := completionOpened(text)
		if completion.IsOpen() {
			t.Fatal("non slash opened", text)
		}
	}

	completion, editor = completionOpenedAt("hello /bu world", 9, skills)
	if completion.Trigger != TriggerSkill || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "hello /skill:bug-analysis world" || editor.BeforeCursor() != "hello /skill:bug-analysis " {
		t.Fatal("replace skill token", editor.Text(), editor.BeforeCursor())
	}
	completion, editor = completionOpenedAt("hello //mo rest", 10, skills)
	if completion.Trigger != TriggerCommand || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "hello //model rest" || editor.BeforeCursor() != "hello //model " {
		t.Fatal("replace command token", editor.Text(), editor.BeforeCursor())
	}
	completion, editor = completionOpenedAt("/bug world", 4, skills)
	if completion.Trigger != TriggerCombined || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/skill:bug-analysis world" {
		t.Fatal("replace combined token", editor.Text())
	}

	// A dismissed recall closes the popup so Up walks history.
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "notes.md"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	var historyEditor Editor
	historyEditor.LoadHistory([]string{"older prompt", "read @notes"})
	historyEditor.PreviousHistory()
	if historyEditor.Text() != "read @notes" {
		t.Fatal("history recall", historyEditor.Text())
	}
	completion = &Completion{}
	completion.RefreshWithWorkspace(&historyEditor, true, nil, &root)
	if !completion.IsOpen() {
		t.Fatal("recalled mention")
	}
	if !completion.HandleKey(NamedKey(KeyUp, 0), &historyEditor) || historyEditor.Text() != "read @notes" {
		t.Fatal("menu up", historyEditor.Text())
	}
	completion.Dismiss(&historyEditor)
	completion.RefreshWithWorkspace(&historyEditor, true, nil, &root)
	if completion.IsOpen() {
		t.Fatal("dismissed recall reopened")
	}
	historyEditor.PreviousHistory()
	if historyEditor.Text() != "older prompt" {
		t.Fatal("history after dismiss", historyEditor.Text())
	}
}

func TestCompletionFileScanningQuotingAndContainment(t *testing.T) {
	workspace := completionWorkspace(t)
	completion, _ := completionOpenedHome("@", &workspace, nil)
	if !completion.IsOpen() || completion.Trigger != TriggerFile || completion.Query != "" {
		t.Fatal("at opens", completion)
	}
	expected := []string{"docs/", "space dir/", "src/", "quoted \"name\".txt", "README.md", "space file.txt"}
	if strings.Join(completionLabels(completion), "|") != strings.Join(expected, "|") {
		t.Fatal("root listing", completionLabels(completion))
	}
	seenFile := false
	for _, item := range completion.Matches {
		if item.Kind != CompletionKindFileSystem {
			t.Fatal("kind", item)
		}
		if item.IsFile {
			seenFile = true
		} else if seenFile {
			t.Fatal("directory after file")
		}
	}

	completion, _ = completionOpenedHome("@src/ma", &workspace, nil)
	if completion.Query != "src/ma" || strings.Join(completionLabels(completion), "|") != "./main.rs" || completion.Matches[0].Insert != "@src/main.rs" {
		t.Fatal("named dir query", completion.Query, completionLabels(completion), completion.Matches)
	}
	completion, _ = completionOpenedHome("@ReAd", &workspace, nil)
	if strings.Join(completionLabels(completion), "|") != "README.md" {
		t.Fatal("case insensitive", completionLabels(completion))
	}
	foundReadme := false
	completion, _ = completionOpenedHome("@rdm", &workspace, nil)
	for _, label := range completionLabels(completion) {
		if label == "README.md" {
			foundReadme = true
		}
	}
	if !foundReadme {
		t.Fatal("fuzzy README", completionLabels(completion))
	}

	completion, editor := completionOpenedHome("@src/ma", &workspace, nil)
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "@src/main.rs" || editor.BeforeCursor() != "@src/main.rs" {
		t.Fatal("accept file", editor.Text())
	}
	completion, editor = completionOpenedHome("@src", &workspace, nil)
	srcIndex := -1
	for index, item := range completion.Matches {
		if item.Label == "src/" {
			srcIndex = index
		}
	}
	if srcIndex < 0 {
		t.Fatal("src directory missing", completionLabels(completion))
	}
	completion.MoveSelection(srcIndex)
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "@src/" || completion.IsOpen() {
		t.Fatal("accept directory", editor.Text())
	}
	completion, editor = completionOpenedHome("@src/", &workspace, nil)
	if strings.Join(completionLabels(completion), "|") != "./lib.rs|./main.rs" || completion.Matches[0].Insert != "@src/lib.rs" {
		t.Fatal("named directory children", completionLabels(completion), completion.Matches[0])
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "@src/lib.rs" {
		t.Fatal("accept child", editor.Text())
	}
	completion, editor = completionOpenedHome("@file", &workspace, nil)
	if completion.Matches[0].Label != "space file.txt" || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "@\"space file.txt\"" {
		t.Fatal("quote file", completionLabels(completion), editor.Text())
	}
	completion, editor = completionOpenedHome("@dir", &workspace, nil)
	if completion.Matches[0].Label != "space dir/" || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "@\"space dir/\"" {
		t.Fatal("quote dir", completionLabels(completion), editor.Text())
	}
	completion, editor = completionOpenedHome("@quoted", &workspace, nil)
	if completion.Matches[0].Label != "quoted \"name\".txt" || !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "@\"quoted \\\"name\\\".txt\"" {
		t.Fatal("escape quote", completionLabels(completion), editor.Text())
	}

	completion, _ = completionOpenedHome("./", &workspace, nil)
	if !completion.IsOpen() || completion.Trigger != TriggerPath || completion.Query != "" {
		t.Fatal("dot slash", completion)
	}
	for _, item := range completion.Matches {
		if !strings.HasPrefix(item.Insert, "./") || strings.HasPrefix(item.Insert, "@") {
			t.Fatal("dot slash insert", item)
		}
	}
	completion, editor = completionOpenedHome("./src/", &workspace, nil)
	if strings.Join(completionLabels(completion), "|") != "./lib.rs|./main.rs" || completion.Matches[0].Insert != "./src/lib.rs" {
		t.Fatal("dot slash child", completionLabels(completion), completion.Matches[0])
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "./src/lib.rs" {
		t.Fatal("dot slash accept", editor.Text())
	}

	for _, text := range []string{"hello/", "http://", "https://example.test/@file", "path/to", "user@example.com", "a./x", "~user/x", "@../workspace", "./../workspace", "./.agent-work/../../workspace", "@.agent-work/../.."} {
		completion, _ := completionOpenedHome(text, &workspace, nil)
		if completion.IsOpen() {
			t.Fatal("unsafe or boundary token opened", text)
		}
	}
	completion, _ = completionOpenedHome("/", &workspace, nil)
	if !completion.IsOpen() || completion.Trigger != TriggerCombined {
		t.Fatal("line start slash changed")
	}
	completion, _ = completionOpenedHome("hi ~/", &workspace, nil)
	if completion.Trigger != TriggerPath {
		t.Fatal("tilde path", completion.Trigger)
	}

	parent := filepath.Dir(workspace)
	if err := os.MkdirAll(filepath.Join(parent, "sibling", "nested"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(parent, "sibling", "nested2"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(parent, "sibling", "nested.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	completion, editor = completionOpenedHome("../sib", &workspace, nil)
	if completion.Trigger != TriggerPath || completion.Query != "sib" || strings.Join(completionLabels(completion), "|") != "sibling/" || completion.Matches[0].Insert != "../sibling/" {
		t.Fatal("parent token", completion.Query, completion.Query, completionLabels(completion), completion.Matches)
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "../sibling/" {
		t.Fatal("parent accept", editor.Text())
	}
	completion, _ = completionOpenedHome("../sibling/", &workspace, nil)
	if strings.Join(completionLabels(completion), "|") != "./nested/|./nested2/|./nested.txt" || completion.Matches[0].Insert != "../sibling/nested/" {
		t.Fatal("parent children", completionLabels(completion), completion.Matches)
	}

	home := filepath.Join(parent, "home")
	for _, directory := range []string{"nested", ".config"} {
		if err := os.MkdirAll(filepath.Join(home, directory), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	for name, content := range map[string]string{"notes.md": "notes", "nested/inside.txt": "inside", ".config/notes.txt": "config"} {
		path := filepath.Join(home, name)
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	completion, editor = completionOpenedHome("~/not", &workspace, &home)
	if completion.Trigger != TriggerPath || strings.Join(completionLabels(completion), "|") != "notes.md" || completion.Matches[0].Insert != "~/notes.md" {
		t.Fatal("home token", completionLabels(completion), completion.Matches)
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "~/notes.md" {
		t.Fatal("home accept", editor.Text())
	}
	completion, _ = completionOpenedHome("~/nest", &workspace, &home)
	if strings.Join(completionLabels(completion), "|") != "nested/" || completion.Matches[0].Insert != "~/nested/" {
		t.Fatal("home directory", completionLabels(completion), completion.Matches)
	}
	completion, _ = completionOpenedHome("~/nested/", &workspace, &home)
	if strings.Join(completionLabels(completion), "|") != "./inside.txt" || completion.Matches[0].Insert != "~/nested/inside.txt" {
		t.Fatal("home children", completionLabels(completion), completion.Matches)
	}
	completion, _ = completionOpenedHome("~/.conf", &workspace, &home)
	if strings.Join(completionLabels(completion), "|") != ".config/" || completion.Matches[0].Insert != "~/.config/" {
		t.Fatal("home hidden", completionLabels(completion), completion.Matches)
	}
	completion, _ = completionOpenedHome("~/.config/../..", &workspace, &home)
	if completion.IsOpen() {
		t.Fatal("home traversal opened")
	}

	// Workspace missing, invalid, or not a directory closes relative file completion.
	missing := filepath.Join(parent, "missing")
	file := filepath.Join(parent, "workspace-file")
	if err := os.WriteFile(file, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, candidate := range []*string{nil, &missing, &file} {
		for _, text := range []string{"@src", "@", "./src"} {
			completion, _ := completionOpenedHome(text, candidate, nil)
			if completion.IsOpen() || len(completion.Matches) != 0 {
				t.Fatal("invalid workspace opened", candidate, text)
			}
		}
	}
	emptyRoot := t.TempDir()
	completion, _ = completionOpenedHome("@src", &emptyRoot, nil)
	if !completion.IsOpen() || len(completion.Matches) != 0 {
		t.Fatal("@ empty state valid root", completion.IsOpen(), completion.Matches)
	}
}

func TestCompletionFileRankingCapsCacheAndSymlinks(t *testing.T) {
	root := t.TempDir()
	workspace := filepath.Join(root, "workspace")
	for _, directory := range []string{".pytest_cache", "scripts", "docs_scan", "Scratch"} {
		if err := os.MkdirAll(filepath.Join(workspace, directory), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	for name := range map[string]string{"opencode.jsonc": "{}", "scale.md": "x", "my_scale.md": "x"} {
		if err := os.WriteFile(filepath.Join(workspace, name), []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	completion, _ := completionOpenedHome("@sc", &workspace, nil)
	expected := "Scratch/|scripts/|scale.md|docs_scan/|my_scale.md|.pytest_cache/|opencode.jsonc"
	if strings.Join(completionLabels(completion), "|") != expected {
		t.Fatal("ranked files", completionLabels(completion))
	}
	completion, _ = completionOpenedHome("@SC", &workspace, nil)
	if strings.Join(completionLabels(completion)[:2], "|") != "Scratch/|scripts/" {
		t.Fatal("case insensitive directories", completionLabels(completion))
	}

	sorted := filepath.Join(root, "sorted")
	for _, directory := range []string{"Zeta", "alpha"} {
		if err := os.MkdirAll(filepath.Join(sorted, directory), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	for _, name := range []string{"Bravo.txt", "apple.txt", "zulu.txt"} {
		if err := os.WriteFile(filepath.Join(sorted, name), []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	completion, _ = completionOpenedHome("@", &sorted, nil)
	if strings.Join(completionLabels(completion), "|") != "alpha/|Zeta/|apple.txt|Bravo.txt|zulu.txt" {
		t.Fatal("directory first sort", completionLabels(completion))
	}

	hidden := filepath.Join(root, "hidden")
	hiddenFiles := map[string]string{
		".agent-work/notes.txt":         "notes",
		".agent-work/subdir/inside.txt": "inside",
		".git/config":                   "git",
		"target/debug/app":              "binary",
		"node_modules/pkg/index.js":     "module",
		"visible.txt":                   "visible",
	}
	for name, content := range hiddenFiles {
		path := filepath.Join(hidden, name)
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	for _, token := range []string{"@", "./"} {
		completion, _ := completionOpenedHome(token, &hidden, nil)
		if strings.Join(completionLabels(completion), "|") != ".agent-work/|visible.txt" {
			t.Fatal("hidden listing", token, completionLabels(completion))
		}
		completion, _ = completionOpenedHome(token+".agent-work/", &hidden, nil)
		if strings.Join(completionLabels(completion), "|") != "./subdir/|./notes.txt" {
			t.Fatal("hidden child listing", token, completionLabels(completion))
		}
	}
	completion, editor := completionOpenedHome("./.agent-work", &hidden, nil)
	if completion.Query != ".agent-work" || strings.Join(completionLabels(completion), "|") != ".agent-work/" || completion.Matches[0].Insert != "./.agent-work/" {
		t.Fatal("hidden accept candidate", completionLabels(completion), completion.Matches)
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "./.agent-work/" {
		t.Fatal("hidden accept", editor.Text())
	}

	// Symlinks are skipped and cannot escape the workspace.
	outside := filepath.Join(root, "outside")
	if err := os.MkdirAll(filepath.Join(outside, "private"), 0o700); err != nil {
		t.Fatal(err)
	}
	for _, link := range []struct{ target, path string }{
		{outside, filepath.Join(workspace, "escape")},
		{outside, filepath.Join(workspace, "secret-link")},
		{filepath.Join(outside, "private", "secret.txt"), filepath.Join(workspace, "secret-file-link")},
	} {
		if err := os.Symlink(link.target, link.path); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(filepath.Join(outside, "private", "secret.txt"), []byte("secret"), 0o600); err != nil {
		t.Fatal(err)
	}
	completion, _ = completionOpenedHome("@", &workspace, nil)
	for _, item := range completion.Matches {
		if strings.Contains(item.Label, "escape") || strings.Contains(item.Label, "secret") {
			t.Fatal("symlink leaked", item)
		}
	}
	completion, _ = completionOpenedHome("@escape/", &workspace, nil)
	if !completion.IsOpen() || len(completion.Matches) != 0 {
		t.Fatal("@ symlink empty state", completion.IsOpen(), completion.Matches)
	}
	completion, _ = completionOpenedHome("./escape/", &workspace, nil)
	if completion.IsOpen() || len(completion.Matches) != 0 {
		t.Fatal("./ symlink should close", completion.IsOpen(), completion.Matches)
	}
	completion, _ = completionOpenedHome("@secret-file-link", &workspace, nil)
	if len(completion.Matches) != 0 {
		t.Fatal("file symlink listed", completion.Matches)
	}

	// Large listing cap and partial flag.
	capRoot := filepath.Join(root, "cap")
	if err := os.MkdirAll(capRoot, 0o700); err != nil {
		t.Fatal(err)
	}
	for index := 0; index < 300; index++ {
		name := filepath.Join(capRoot, "file-"+pad3(index)+".txt")
		if err := os.WriteFile(name, []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	completion, _ = completionOpenedHome("@file-", &capRoot, nil)
	if len(completion.Matches) != 256 || completion.Matches[0].Label != "file-000.txt" || completion.Matches[255].Label != "file-255.txt" {
		t.Fatal("file cap", len(completion.Matches), completion.Matches[0].Label, completion.Matches[255].Label)
	}

	// Unchanged input reuses the snapshot until Ctrl+R.
	cacheRoot := t.TempDir()
	if err := os.WriteFile(filepath.Join(cacheRoot, "alpha.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	editor = completionEditor("@alpha")
	completion = &Completion{}
	completion.RefreshWithWorkspace(editor, true, nil, &cacheRoot)
	if len(completion.Matches) != 1 {
		t.Fatal("cache initial", completion.Matches)
	}
	if err := os.WriteFile(filepath.Join(cacheRoot, "alpha-two.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	completion.RefreshWithWorkspace(editor, true, nil, &cacheRoot)
	if len(completion.Matches) != 1 {
		t.Fatal("cache read without change")
	}
	if !completion.HandleKey(Key{Code: KeyChar, Rune: 'r', Mods: KeyModCtrl}, editor) {
		t.Fatal("ctrl r not consumed")
	}
	completion.RefreshWithWorkspace(editor, true, nil, &cacheRoot)
	if len(completion.Matches) != 2 || completion.IsPartial() {
		t.Fatal("ctrl r refresh", completion.Matches, completion.IsPartial())
	}
}

func pad3(number int) string {
	return string([]byte{byte('0' + number/100), byte('0' + number/10%10), byte('0' + number%10)})
}

func TestCompletionAbsoluteFsAndRendering(t *testing.T) {
	root := t.TempDir()
	child := filepath.Join(root, "child space")
	if err := os.MkdirAll(filepath.Join(child, "grandchild"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child, "grandchild", "deep.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(child, "leaf.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}

	completion := &Completion{}
	completion.Refresh(completionEditor("@/"), true, nil)
	if !completion.IsOpen() || len(completion.Matches) == 0 || len(completion.Matches) > 256 {
		t.Fatal("absolute root", completion.IsOpen(), len(completion.Matches))
	}
	for _, item := range completion.Matches {
		if !strings.HasPrefix(item.Insert, "@/") {
			t.Fatal("absolute insert", item)
		}
	}

	editor := completionEditor("@" + root + "/chi")
	completion = &Completion{}
	completion.Refresh(editor, true, nil)
	if !completion.IsOpen() || len(completion.Matches) != 1 || completion.Matches[0].Label != "./child space/" {
		t.Fatal("absolute child candidate", completion.IsOpen(), completionLabels(completion))
	}
	if !completion.Accept(editor) {
		t.Fatal("absolute accept start", editor.Text())
	}
	expected := "@\"" + child + "/\""
	if editor.Text() != expected {
		t.Fatal("absolute directory accept", editor.Text(), expected)
	}
	completion.Refresh(editor, true, nil)
	if strings.Join(completionLabels(completion), "|") != "./grandchild/|./leaf.txt" {
		t.Fatal("absolute directory children", completionLabels(completion))
	}

	// Quoted absolute tokens stay one token and parse escapes.
	editor = completionEditor("@\"space name.txt\"")
	completion = &Completion{}
	completion.Refresh(editor, true, nil)
	if completion.IsOpen() {
		t.Fatal("missing quoted file should close")
	}
	quoted := filepath.Join(root, "quote \"name\".txt")
	if err := os.WriteFile(quoted, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	completion, _ = completionOpenedWith("@\""+strings.ReplaceAll(root, "\\", "\\\\")+"/quote \\\"name\\\".txt\"", nil)
	if !completion.IsOpen() || len(completion.Matches) != 1 || completion.Matches[0].Label != "./quote \"name\".txt" {
		t.Fatal("quoted absolute match", completion.IsOpen(), completion.Matches)
	}

	// Mid-token cursor preserves prose and suffix.
	prefix := "before @" + root + "/child"
	editor = completionEditorAt(prefix+"TAIL after", utf8.RuneCountInString(prefix))
	completion = &Completion{}
	completion.Refresh(editor, true, nil)
	completion.Matches = []CompletionItem{{Label: "./child space/", Insert: "@\"" + child + "/\"", Kind: CompletionKindFileSystem}}
	completion.Selected = 0
	if !completion.Accept(editor) {
		t.Fatal("mid token accept failed")
	}
	if editor.Text() != "before @\""+child+"/\"TAIL after" || editor.BeforeCursor() != "before @\""+child+"/\"" {
		t.Fatal("mid token preserve", editor.Text(), editor.BeforeCursor())
	}

	// /fs completion keeps its command token.
	fsRoot := t.TempDir()
	if err := os.MkdirAll(filepath.Join(fsRoot, "references"), 0o700); err != nil {
		t.Fatal(err)
	}
	completion, editor = completionOpenedHome("/fs re", &fsRoot, nil)
	if !completion.IsOpen() || completion.Trigger != TriggerPath {
		t.Fatal("fs completion", completion.IsOpen(), completion.Trigger)
	}
	if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != "/fs references/" {
		t.Fatal("fs accept", editor.Text())
	}

	// Absolute scope works without a workspace and replaces relative results.
	absRoot := t.TempDir()
	relativeRoot := t.TempDir()
	if err := os.WriteFile(filepath.Join(absRoot, "absolute.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(relativeRoot, "relative.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	absoluteEditor := completionEditor("@/" + strings.TrimPrefix(absRoot, "/") + "/")
	completion = &Completion{}
	completion.RefreshWithHome(absoluteEditor, true, nil, nil, nil)
	if strings.Join(completionLabels(completion), "|") != "./absolute.txt" {
		t.Fatal("absolute without workspace", completionLabels(completion))
	}
	completion.RefreshWithHome(completionEditor("@"), true, nil, &relativeRoot, nil)
	if strings.Join(completionLabels(completion), "|") != "relative.txt" {
		t.Fatal("relative replace", completionLabels(completion))
	}
	completion.RefreshWithHome(absoluteEditor, true, nil, nil, nil)
	if strings.Join(completionLabels(completion), "|") != "./absolute.txt" {
		t.Fatal("absolute restore", completionLabels(completion))
	}

	if PopupRect(Rect{0, 0, 5, 6}, Rect{8, 4, 20, 1}, 3) != (Rect{0, 1, 5, 3}) {
		t.Fatal("popup narrow")
	}
	if PopupRect(Rect{2, 1, 4, 3}, Rect{9, 0, 30, 1}, 5) != (Rect{2, 1, 4, 3}) {
		t.Fatal("popup clamp")
	}
	if PopupRect(Rect{0, 0, 20, 10}, Rect{2, 8, 16, 1}, 3) != (Rect{2, 5, 16, 3}) {
		t.Fatal("popup above")
	}
	if PopupRect(Rect{0, 0, 20, 10}, Rect{2, 1, 16, 1}, 3) != (Rect{2, 2, 16, 3}) {
		t.Fatal("popup below")
	}

	skills := completionSkillsSample()
	completion, _ = completionOpenedWith("hello /", skills)
	rows := completionRenderRow(t, completion, 80, 8)
	if !strings.HasPrefix(rows[0], "Skills · 3 matches") || !strings.Contains(rows[4], "Tab insert · Enter send · Esc close") {
		t.Fatal("rendered framing", rows)
	}
	for index := 1; index <= 3; index++ {
		if !strings.Contains(rows[index], "Skill | ") || strings.Count(rows[index], " | ") != 1 || strings.Contains(rows[index], "Triage") {
			t.Fatal("rendered skill row", rows[index])
		}
	}
	if !strings.Contains(strings.Join(rows[1:4], "\n"), "Skill | skill:bug-analysis") {
		t.Fatal("rendered skill name", rows[1:4])
	}
	completion, _ = completionOpened("//mo")
	rows = completionRenderRow(t, completion, 80, 6)
	joined := strings.Join(rows, "\n")
	if !strings.Contains(joined, "Command | model") {
		t.Fatal("rendered command row", rows)
	}
	completion, _ = completionOpenedWith("hello /", skills)
	rows = completionRenderRow(t, completion, 24, 8)
	if len([]rune(rows[1])) != 24 || !strings.Contains(rows[1], "Skill | ") || (!strings.HasSuffix(rows[1], "…") && !strings.HasSuffix(rows[1], "...")) {
		t.Fatal("rendered ellipsis", rows[1])
	}
	rows = completionRenderRow(t, completion, 9, 8)
	if !strings.HasSuffix(strings.TrimRight(rows[1], " "), "Skill |") {
		t.Fatal("rendered separator only", rows[1])
	}
	rows = completionRenderRow(t, completion, 8, 8)
	if !strings.HasSuffix(strings.TrimRight(rows[1], " "), "Skill") || strings.Contains(rows[1], "|") {
		t.Fatal("rendered type only", rows[1])
	}
	for _, width := range []int{1, 2, 3, 4, 5, 6, 7, 10, 20} {
		rows := completionRenderRow(t, completion, width, 8)
		if utf8.RuneCountInString(rows[1]) != width {
			t.Fatal("narrow row width", width, rows[1])
		}
	}

	completion, _ = completionOpenedWith("hello /", skills)
	partialRender := *completion
	partialRender.Partial = true
	rows = completionRenderRow(t, &partialRender, 70, 10)
	joined = strings.Join(rows, "\n")
	if !strings.Contains(joined, "partial list") || !strings.Contains(joined, "Ctrl+R refresh") {
		t.Fatal("rendered partial footer", rows)
	}
}

// Equal gap scores rank by the position of the first match, as in Rust.
func TestCompletionFuzzyTieUsesTheStartPosition(t *testing.T) {
	var labels []string
	for _, item := range RankCompletion("insete", TriggerCommand, nil) {
		labels = append(labels, item.Label)
	}
	if len(labels) < 2 || labels[0] != "fs" || labels[1] != "agents" {
		t.Fatal(labels)
	}
}
