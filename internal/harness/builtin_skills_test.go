package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

func localSkill(t *testing.T, config Config, name, source string) string {
	t.Helper()
	return skillFile(t, filepath.Join(config.StateDir, "skills", name, "SKILL.md"), source)
}

func listedSkills(t *testing.T, config Config) []string {
	t.Helper()
	list, err := NewResources(config).Execute(t.Context(), jsontext.Value(`{"action":"list"}`), nil)
	must(t, err)
	var listed struct {
		Resources []struct {
			Name        string `json:"name"`
			Description string `json:"description"`
		} `json:"resources"`
	}
	must(t, json.Unmarshal([]byte(list), &listed))
	names := []string{}
	for _, entry := range listed.Resources {
		if utf8.RuneCountInString(entry.Description) > 200 {
			t.Fatal("long description", entry.Name)
		}
		names = append(names, entry.Name)
	}
	return names
}

func userSkill(t *testing.T, config Config, name string) bool {
	t.Helper()
	skills, err := NewResources(config).Skills()
	must(t, err)
	return slices.ContainsFunc(skills, func(skill SkillSummary) bool { return skill.Name == name })
}

func TestSystemPromptNamesOnlyVisibleSkills(t *testing.T) {
	config := referenceConfig(t)
	system, err := SystemPrompt(&config)
	must(t, err)
	if strings.Contains(system, "<available_skills>") {
		t.Fatal("a skill list without agent skills")
	}
	description := strings.Repeat("d", 200)
	visible := "---\nname: visible\ndescription: " + description + "\n---\nPRIVATE_BODY"
	localSkill(t, config, "visible", visible)
	localSkill(t, config, "hidden", "---\nname: hidden\ndescription: HIDDEN_DESCRIPTION\ndisable-model-invocation: true\n---\nHIDDEN_BODY")
	// An identical workspace source resolves to the one skill name.
	skillFile(t, filepath.Join(config.Workspace, "skills/visible/SKILL.md"), visible)
	system, err = SystemPrompt(&config)
	must(t, err)
	_, section, _ := strings.Cut(system, "<available_skills>")
	section, _, found := strings.Cut(section, "</available_skills>")
	child, err := ChildSystemPrompt(&config)
	must(t, err)
	if !found || section != "\n- visible\n" || strings.Contains(system, description) || strings.Contains(system, "PRIVATE_BODY") ||
		!strings.Contains(child, section) {
		t.Fatalf("%q", section)
	}
}

func TestSkillDescriptionsAreBoundedWithoutRewritingSources(t *testing.T) {
	config := referenceConfig(t)
	source := "---\nname: short-meta\ndescription: " + strings.Repeat("x", 220) + "\n---\nUNCHANGED BODY"
	global := localSkill(t, config, "short-meta", source)
	nativeSource := strings.ReplaceAll(source, "short-meta", "native-meta")
	native := skillFile(t, filepath.Join(config.Workspace, "skills/native-meta/SKILL.md"), nativeSource)
	inventory, err := NewResources(config).SkillInventory()
	must(t, err)
	for _, skill := range inventory {
		if skill.Description == "" || utf8.RuneCountInString(skill.Description) > 200 {
			t.Fatal(skill.Name, skill.Description)
		}
	}
	listedSkills(t, config)
	for _, name := range []string{"short-meta", "native-meta"} {
		invocation, err := NewResources(config).InvokeManual(name)
		must(t, err)
		if invocation.Text != "UNCHANGED BODY" {
			t.Fatal(invocation.Text)
		}
	}
	for path, want := range map[string]string{global: source, native: nativeSource} {
		data, err := os.ReadFile(path)
		must(t, err)
		if string(data) != want {
			t.Fatal("source changed", path)
		}
	}
}

func TestBundledSkillsAreManualOnlyAndCanBeReplaced(t *testing.T) {
	config := referenceConfig(t)
	resources := NewResources(config)
	skills, err := resources.Skills()
	must(t, err)
	if len(skills) != 10 || slices.ContainsFunc(skills, func(s SkillSummary) bool { return !strings.HasPrefix(s.Path, "builtin") || s.ModelInvocable }) {
		t.Fatal(skills)
	}
	invocation, err := resources.InvokeManual("todo-solver")
	if err != nil || !strings.Contains(invocation.Text, "TODO Solver") || !invocation.UntrustedReferenceText {
		t.Fatal(err)
	}
	if names := listedSkills(t, config); len(names) != 0 {
		t.Fatal(names)
	}
	if _, err := resourceRequest(t, config, "load", "todo-solver"); err == nil {
		t.Fatal("the agent loaded a manual skill")
	}
	reference, err := resourceRequest(t, config, "reference", "todo-solver/references/STE_WRITING.md")
	must(t, err)
	var read struct {
		Text      string `json:"text"`
		Untrusted bool   `json:"untrusted_reference_text"`
	}
	must(t, json.Unmarshal([]byte(reference), &read))
	shipped, err := os.ReadFile("../../skills/todo-solver/references/STE_WRITING.md")
	must(t, err)
	if read.Text != string(shipped) || !read.Untrusted {
		t.Fatal("reference text")
	}
	for _, name := range []string{"../todo-solver/references/STE_WRITING.md", "todo-solver/../SKILL.md", "todo-solver/SKILL.md"} {
		if _, err := resourceRequest(t, config, "reference", name); err == nil {
			t.Fatal(name)
		}
	}
	for _, name := range []string{"spec-planner", "spec-solver"} {
		mention := "/skill:" + name
		prompt, loaded := ExpandMentions(&config, mention)
		if _, err := resources.InvokeManual(name); err == nil || userSkill(t, config, name) || prompt != mention || len(loaded) != 0 {
			t.Fatal(name)
		}
		if _, err := resourceRequest(t, config, "reference", name+"/references/STE_WRITING.md"); err == nil {
			t.Fatal(name)
		}
	}

	// A local copy wins, and its removal restores the bundle.
	path := localSkill(t, config, "todo-solver", "---\nname: todo-solver\ndescription: Local solver\n---\nLOCAL BODY")
	local, err := NewResources(config).InvokeManual("todo-solver")
	must(t, err)
	inventory, err := NewResources(config).SkillInventory()
	must(t, err)
	index := slices.IndexFunc(inventory, func(s SkillSummary) bool { return s.Name == "todo-solver" })
	if local.Text != "LOCAL BODY" || index < 0 || !filepath.IsAbs(inventory[index].Path) {
		t.Fatal(local.Text, index)
	}
	if _, err := resourceRequest(t, config, "reference", "todo-solver/references/STE_WRITING.md"); err == nil {
		t.Fatal("the bundle reference replaced a local skill")
	}
	must(t, os.Remove(path))
	if restored, err := NewResources(config).InvokeManual("todo-solver"); err != nil || !strings.Contains(restored.Text, "TODO Solver") {
		t.Fatal(err)
	}

	// A bad or linked local copy blocks the fallback for its own name only.
	for _, broken := range []func(){
		func() { localSkill(t, config, "todo-solver", "invalid skill") },
		func() {
			must(t, os.Remove(path))
			must(t, os.Symlink(filepath.Join(t.TempDir(), "missing"), path))
		},
	} {
		broken()
		resources := NewResources(config)
		if _, err := resources.InvokeManual("todo-solver"); err == nil {
			t.Fatal("fallback")
		}
		if _, err := resources.InvokeManual("format-commit"); err != nil {
			t.Fatal(err)
		}
	}
}

func TestSkillPreferencesControlBothInvocationPaths(t *testing.T) {
	config := referenceConfig(t)
	localSkill(t, config, "independent", "---\nname: independent\ndescription: Independent visibility\n---\nBODY")
	localSkill(t, config, "blocked", "---\nname: blocked\ndescription: Frontmatter restriction\ndisable-model-invocation: true\n---\nBODY")
	for _, agentVisible := range []bool{false, true} {
		for _, userVisible := range []bool{false, true} {
			preference := SkillPreference{Enabled: true, AgentVisible: agentVisible, UserVisible: userVisible}
			config.Skills = map[string]SkillPreference{"independent": preference, "blocked": preference}
			resources := NewResources(config)
			for _, name := range []string{"independent", "blocked"} {
				if _, err := resources.InvokeManual(name); (err == nil) != userVisible || userSkill(t, config, name) != userVisible {
					t.Fatal(name, agentVisible, userVisible, err)
				}
			}
			_, open := resourceRequest(t, config, "load", "independent")
			_, closed := resourceRequest(t, config, "load", "blocked")
			if (open == nil) != agentVisible || closed == nil {
				t.Fatal(agentVisible, userVisible, open, closed)
			}
		}
	}

	config.Skills = map[string]SkillPreference{
		"todo-solver":  {Enabled: false, AgentVisible: true, UserVisible: true},
		"bug-analysis": {Enabled: true, AgentVisible: true, UserVisible: true},
	}
	if _, err := NewResources(config).InvokeManual("todo-solver"); err == nil || userSkill(t, config, "todo-solver") {
		t.Fatal("a disabled skill is usable")
	}
	names := listedSkills(t, config)
	loaded, err := resourceRequest(t, config, "load", "bug-analysis")
	must(t, err)
	if !slices.Contains(names, "bug-analysis") || !strings.Contains(loaded, "Do not propose a fix from an error message alone") {
		t.Fatal(names)
	}
	for _, name := range []string{"todo-solver", "format-commit"} {
		if _, err := resourceRequest(t, config, "load", name); err == nil {
			t.Fatal("loaded", name)
		}
	}

	// An older preference without user_visible keeps manual invocation.
	path := skillFile(t, filepath.Join(t.TempDir(), "config.yml"), "skills:\n  legacy:\n    enabled: true\n    agent_visible: false\n")
	saved, err := LoadConfig(path)
	must(t, err)
	if !saved.Skills["legacy"].UserVisible {
		t.Fatal(saved.Skills["legacy"])
	}
}

func TestInstalledSkillExplainsItsSource(t *testing.T) {
	config := referenceConfig(t)
	localSkill(t, config, "bug-analysis", bundledSource(t, "bug-analysis"))
	skillFile(t, filepath.Join(config.StateDir, "skills/bug-analysis/references/STE_WRITING.md"), "LOCAL WRITING RULES")
	prompt, loaded := ExpandMentions(&config, "/skill:bug-analysis")
	if len(loaded) != 1 || !strings.Contains(prompt, "global-skills is a source label, not a filesystem path") ||
		!strings.Contains(prompt, "discover_resources: type=Resource, load=bug-analysis/<relative path>") || strings.Contains(prompt, config.StateDir) {
		t.Fatal(prompt)
	}
	config.Skills = map[string]SkillPreference{"bug-analysis": {Enabled: true, AgentVisible: true, UserVisible: true}}
	output, err := resourceRequest(t, config, "load", "bug-analysis")
	must(t, err)
	if !strings.Contains(output, "not a filesystem path") || !strings.Contains(output, "LOCAL WRITING RULES") || strings.Contains(output, config.StateDir) {
		t.Fatal(output)
	}
}

func settingsEntry(t *testing.T, snapshot protocol.SettingsSnapshot, key string) protocol.Setting {
	t.Helper()
	for _, entry := range snapshot.Entries {
		if entry.Key == key {
			return entry
		}
	}
	t.Fatal("no entry", key)
	return protocol.Setting{}
}

func TestSkillSettingsRows(t *testing.T) {
	config := referenceConfig(t)
	must(t, EnsureLayout(config.StateDir))
	path := filepath.Join(config.StateDir, "config.yml")
	must(t, config.SaveYAML(path))
	store := NewSettingsStore(filepath.Join(config.StateDir, "settings.json"))
	snapshot, err := store.Snapshot(&config)
	must(t, err)
	changes := map[string]jsontext.Value{}
	for field, value := range map[string]string{"enabled": "false", "agent_visible": "true", "user_visible": "false"} {
		key := "skills.todo-solver." + field
		changes[key] = jsontext.Value(value)
		if entry := settingsEntry(t, snapshot, key); entry.Kind != "boolean" || entry.Source != "Built-in" || entry.Group != "AI Capabilities" {
			t.Fatalf("%+v", entry)
		}
	}
	update := protocol.SettingsUpdate{Revision: snapshot.Revision, Changes: changes}
	must(t, update.Validate())
	if len(protocol.RestartKeys(changes)) != 3 {
		t.Fatal(protocol.RestartKeys(changes))
	}
	_, err = store.Apply(update)
	must(t, err)
	saved, err := LoadConfig(path)
	must(t, err)
	if preference := saved.Skills["todo-solver"]; preference.Enabled || !preference.AgentVisible || preference.UserVisible {
		t.Fatalf("%+v", preference)
	}
	if _, err := NewResources(saved).InvokeManual("todo-solver"); err == nil {
		t.Fatal("a saved preference had no effect")
	}
	for _, key := range []string{"skills../enabled", "skills.foo.unknown", "skills..enabled", "skills.foo.bar.enabled", "skills.todo-solver.invocation"} {
		if (protocol.SettingsUpdate{Changes: map[string]jsontext.Value{key: jsontext.Value("true")}}).Validate() == nil {
			t.Fatal("accepted", key)
		}
	}
}

func TestSettingsInvocationMatchesTheAgentCatalog(t *testing.T) {
	config := referenceConfig(t)
	localSkill(t, config, "agent-skill", "---\nname: agent-skill\ndescription: Available to the agent\n---\nBODY")
	config.Skills = map[string]SkillPreference{"todo-solver": {Enabled: true, AgentVisible: true, UserVisible: true}}
	listed := listedSkills(t, config)
	inventory, err := NewResources(config).SkillInventory()
	must(t, err)
	snapshot := SettingsInventory(&config)
	for _, skill := range inventory {
		entry := settingsEntry(t, snapshot, "skills."+skill.Name+".invocation")
		if (string(entry.Value) == `"agent"`) != slices.Contains(listed, skill.Name) {
			t.Fatal(skill.Name, string(entry.Value))
		}
		if entry.Kind != "read-only" || entry.Restriction == nil {
			t.Fatalf("%+v", entry)
		}
	}
	// Frontmatter wins over a saved visibility, and the row reports the run.
	config.Skills = map[string]SkillPreference{}
	must(t, EnsureLayout(config.StateDir))
	path := filepath.Join(config.StateDir, "config.yml")
	must(t, config.SaveYAML(path))
	store := NewSettingsStore(filepath.Join(config.StateDir, "settings.json"))
	_, err = store.Apply(protocol.SettingsUpdate{Changes: map[string]jsontext.Value{"skills.bug-analysis.agent_visible": jsontext.Value("true")}})
	must(t, err)
	current, err := store.Snapshot(&config)
	must(t, err)
	preference := settingsEntry(t, current, "skills.bug-analysis.agent_visible")
	access := settingsEntry(t, current, "skills.bug-analysis.invocation")
	if string(preference.Saved) != "true" || !strings.Contains(string(access.Value), "manual") || (len(access.Saved) != 0 && string(access.Saved) != "null") {
		t.Fatalf("%+v %+v", preference, access)
	}
}

func TestSharedWritingReferencesStayIdentical(t *testing.T) {
	paths, err := filepath.Glob("../../skills/*/references/STE_WRITING.md")
	must(t, err)
	if len(paths) != 8 {
		t.Fatal(paths)
	}
	canonical, err := os.ReadFile(paths[0])
	must(t, err)
	for _, path := range paths[1:] {
		data, err := os.ReadFile(path)
		must(t, err)
		if string(data) != string(canonical) {
			t.Fatal(path, "diverged")
		}
	}
}

func TestPartialSkillPreferenceUsesTheDefaults(t *testing.T) {
	path := skillFile(t, filepath.Join(t.TempDir(), "config.yml"), "skills:\n  empty: {}\n  hidden:\n    user_visible: false\n")
	saved, err := LoadConfig(path)
	must(t, err)
	want := DefaultSkillPreference()
	if saved.Skills["empty"] != want {
		t.Fatalf("%+v", saved.Skills["empty"])
	}
	want.UserVisible = false
	if saved.Skills["hidden"] != want {
		t.Fatalf("%+v", saved.Skills["hidden"])
	}
	for _, text := range []string{"skills:\n  a:\n    other: true\n", "skills:\n  a: null\n", "skills:\n  a:\n    enabled: null\n"} {
		if _, err := LoadConfig(skillFile(t, path, text)); err == nil {
			t.Fatal("accepted", text)
		}
	}
}
