package harness

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func (f *skillFixture) run(request string) (string, error) {
	return NewResources(f.config).Execute(context.Background(), []byte(request), nil)
}

func (f *skillFixture) manual(name string) Invocation {
	f.t.Helper()
	invocation, err := NewResources(f.config).InvokeManual(name)
	must(f.t, err)
	return invocation
}

func TestSkillRootDiscoveryIsSortedAndTrustedPerFile(t *testing.T) {
	f := newSkillFixture(t)
	for _, name := range []string{"zeta", "hidden", "alpha", "untrusted"} {
		text := skillText(name, name+" body.")
		if name == "hidden" {
			text = "---\nname: hidden\ndescription: Hidden\ndisable-model-invocation: true\n---\nhidden body."
		}
		path := "roots/" + name + "/SKILL.md"
		f.write(filepath.Join(f.config.Workspace, path), text, 0o644)
		if name != "untrusted" {
			f.trust(path, text)
		}
	}
	f.entry("repo", ResourceSkillRoot, "roots")
	if names := f.names(); !slices.Equal(names, []string{"alpha", "hidden", "zeta"}) {
		t.Fatal(names)
	}
	list, err := f.run(`{"action":"list"}`)
	again, _ := f.run(`{"action":"list"}`)
	if err != nil || list != again || strings.Contains(list, "hidden") || strings.Index(list, "alpha") > strings.Index(list, "zeta") ||
		strings.Contains(list, "SKILL.md") || strings.Contains(list, f.config.Workspace) || strings.Contains(list, "body.") {
		t.Fatal(list, err)
	}
	invocation := f.manual("hidden")
	encoded := string(mustJSON(invocation))
	if invocation.Text != "hidden body." || invocation.ModelInvocable || !invocation.UntrustedReferenceText || invocation.Frontmatter == nil ||
		!invocation.Frontmatter.DisableModelInvocation || strings.Contains(encoded, "allowed-tools") {
		t.Fatal(encoded)
	}
	for _, name := range []string{"hidden", "untrusted"} {
		if _, err := f.run(`{"action":"load","name":"` + name + `"}`); err == nil {
			t.Fatal("loaded", name)
		}
	}
	if loaded, err := f.run(`{"action":"load","name":"alpha"}`); err != nil || !strings.Contains(loaded, "alpha body.") {
		t.Fatal(loaded, err)
	}
}

func TestResourceEntriesAreValidated(t *testing.T) {
	base := func(entries ...ResourceEntry) Config {
		config := DefaultConfig()
		config.Workspace, config.StateDir = t.TempDir(), filepath.Join(t.TempDir(), "state")
		config.Resources = entries
		return config
	}
	entry := func(name string, kind ResourceKind, path string) ResourceEntry {
		return ResourceEntry{Name: name, Kind: kind, Description: "description", Path: path}
	}
	valid := base(entry("fixture", ResourcePrompt, "prompt.md"))
	must(t, valid.Validate())
	roots := []ResourceEntry{}
	for _, name := range strings.Fields("a b c d e f g h i") {
		roots = append(roots, entry(name, ResourceSkillRoot, "skills-"+name))
	}
	for name, config := range map[string]Config{
		"duplicate":     base(valid.Resources[0], valid.Resources[0]),
		"escape":        base(entry("fixture", ResourcePrompt, "../outside")),
		"absolute root": base(entry("repo", ResourceSkillRoot, "/tmp/skills")),
		"nine roots":    base(roots...),
	} {
		if config.Validate() == nil {
			t.Error("accepted", name)
		}
	}
	for _, text := range []string{`{"name":"f","kind":"execute","description":"d","path":"file"}`,
		`{"name":"f","kind":"skill","description":"d","path":"file","grant":"act"}`} {
		var got ResourceEntry
		if protocol.Decode([]byte(text), &got) == nil && func() bool { c := base(got); return c.Validate() == nil }() {
			t.Error("decoded", text)
		}
	}
}

func TestSymlinkedSkillRootFailsEvenWhenTrusted(t *testing.T) {
	f := newSkillFixture(t)
	text := f.workspaceSkill("real/linked/SKILL.md", "linked")
	f.link("real", filepath.Join(f.config.Workspace, "roots"))
	f.entry("repo", ResourceSkillRoot, "roots")
	f.trust("roots/linked/SKILL.md", text)
	f.refuses("non-symlink directory")
}

func TestNativeSkillDiscoveryTrustAndReload(t *testing.T) {
	f := newSkillFixture(t)
	if names := f.names(); len(names) != 0 {
		t.Fatal(names)
	}
	f.workspaceSkill("skills/SKILL.md", "root-default")
	text := f.workspaceSkill("skills/foo/SKILL.md", "foo")
	if names := f.names(); !slices.Equal(names, []string{"foo", "root-default"}) {
		t.Fatal(names)
	}
	loaded, err := f.run(`{"action":"load","name":"foo"}`)
	if err != nil || !strings.Contains(loaded, sha256Hex([]byte(text))) || strings.Contains(loaded, "SKILL.md") ||
		strings.Contains(loaded, f.config.Workspace) {
		t.Fatal(loaded, err)
	}
	if first := f.manual("foo"); first.Text != "foo body." {
		t.Fatal(first)
	}
	replacement := skillText("foo", "bar body.")
	f.write(filepath.Join(f.config.Workspace, "skills/foo/SKILL.md"), replacement, 0o644)
	if got := f.manual("foo"); got.Text != "bar body." || got.SHA256 != sha256Hex([]byte(replacement)) {
		t.Fatal(got)
	}

	// A configured root omits untrusted files. An explicit entry for the
	// native root keeps the trust gate for it.
	f.workspaceSkill("configured/untrusted/SKILL.md", "untrusted")
	f.entry("configured", ResourceSkillRoot, "configured")
	if names := f.names(); !slices.Equal(names, []string{"foo", "root-default"}) {
		t.Fatal(names)
	}
	f.config.Resources = nil
	f.entry("repo", ResourceSkillRoot, "skills")
	if names := f.names(); len(names) != 0 {
		t.Fatal(names)
	}
}

func TestPromptEntriesCountTowardTheCatalogBound(t *testing.T) {
	f := newSkillFixture(t)
	for _, name := range []string{"alpha", "beta"} {
		f.trust("mixed/"+name+"/SKILL.md", f.workspaceSkill("mixed/"+name+"/SKILL.md", name))
	}
	prompt := func(index int) {
		f.entry(strings.Repeat("p", index+1), ResourcePrompt, "prompts/"+strings.Repeat("p", index+1)+".md")
	}
	for index := range 30 {
		prompt(index)
	}
	f.entry("mixed", ResourceSkillRoot, "mixed")
	if names := f.names(); len(names) != 2 {
		t.Fatal(names)
	}
	prompt(30)
	f.refuses("exceeds 32 entries")
}

func TestGlobalSkillsListLoadAndMention(t *testing.T) {
	f := newSkillFixture(t)
	manual := "---\nname: global-manual\ndescription: Global manual\ndisable-model-invocation: true\n---\nGLOBAL MANUAL BODY."
	open := skillText("global-open", "GLOBAL OPEN BODY.")
	f.globalSkill("global-manual", manual, 0o600)
	f.globalSkill("global-open", open, 0o600)
	skills, err := NewResources(f.config).Skills()
	must(t, err)
	if len(skills) != 2 || skills[0].Name != "global-manual" || skills[0].ModelInvocable || !skills[1].ModelInvocable ||
		skills[1].Path != filepath.Join(f.config.StateDir, "skills/global-open/SKILL.md") {
		t.Fatal(skills)
	}
	list, err := f.run(`{"action":"list"}`)
	if err != nil || strings.Contains(list, "global-manual") || !strings.Contains(list, "global-open") ||
		strings.Contains(list, f.config.StateDir) || strings.Contains(list, "GLOBAL OPEN BODY.") {
		t.Fatal(list, err)
	}
	loaded, err := f.run(`{"action":"load","name":"global-open"}`)
	if err != nil || !strings.Contains(loaded, "GLOBAL OPEN BODY.") || !strings.Contains(loaded, sha256Hex([]byte(open))) || strings.Contains(loaded, f.config.StateDir) {
		t.Fatal(loaded, err)
	}
	if _, err := f.run(`{"action":"load","name":"global-manual"}`); err == nil {
		t.Fatal("model loaded a manual skill")
	}
	invocation := f.manual("global-manual")
	if invocation.Invocation != "manual" || invocation.SHA256 != sha256Hex([]byte(manual)) || !filepath.IsAbs(invocation.Path) ||
		strings.Contains(string(mustJSON(invocation)), f.config.StateDir) {
		t.Fatal(string(mustJSON(invocation)))
	}
	expanded, mentioned := ExpandMentions(&f.config, "Use /skill:global-manual")
	if len(mentioned) != 1 || !strings.Contains(expanded, "GLOBAL MANUAL BODY.") || !strings.Contains(expanded, `location="global-skills"`) ||
		strings.Contains(expanded, f.config.StateDir) {
		t.Fatal(expanded)
	}
	for _, name := range []string{"../global-open", "skills/global-open"} {
		if _, err := NewResources(f.config).InvokeManual(name); err == nil {
			t.Fatal("traversal accepted", name)
		}
	}
}

func TestGlobalSkillRootsFailClosed(t *testing.T) {
	f := newSkillFixture(t)
	f.write(filepath.Join(f.root, "outside/skills/outside/SKILL.md"), skillText("outside", "body"), 0o600)
	f.mkdir(f.config.StateDir, 0o700)
	f.link(filepath.Join(f.root, "outside/skills"), filepath.Join(f.config.StateDir, "skills"))
	f.refuses("global skill root must be a non-symlink directory")
	must(t, os.Remove(filepath.Join(f.config.StateDir, "skills")))
	f.write(filepath.Join(f.config.StateDir, "skills"), "not a directory", 0o600)
	f.refuses("global skill root must be a non-symlink directory")

	f = newSkillFixture(t)
	f.globalSkill("global", skillText("global", "body"), 0o600)
	for index := range 8 {
		name := string(rune('a' + index))
		f.mkdir(filepath.Join(f.config.Workspace, "roots", name), 0o755)
		f.entry(name, ResourceSkillRoot, "roots/"+name)
	}
	f.refuses("8 skill roots")
}

func TestApplicationSnapshotSkillCatalog(t *testing.T) {
	var workspace string
	snapshot := func(edit func(*Config)) (map[string]any, string) {
		t.Helper()
		app := liveApp(t, func(c *Config) {
			workspace = c.Workspace
			c.DelegationEnabled = false
			c.Skills = map[string]SkillPreference{}
			for _, name := range builtinSkillNames {
				c.Skills[name] = SkillPreference{}
			}
			edit(c)
		})
		view := app.Snapshot()
		return view, string(mustJSON(view["skills"]))
	}
	write := func(path, text string) {
		must(t, os.MkdirAll(filepath.Dir(path), 0o700))
		must(t, os.WriteFile(path, []byte(text), 0o600))
	}

	if _, got := snapshot(func(*Config) {}); got != `[]` {
		t.Fatal(got)
	}
	// A broken catalog gives an empty list, not a failed open.
	if _, got := snapshot(func(c *Config) {
		write(filepath.Join(c.Workspace, "SKILL.md"), skillText("untrusted", "body"))
		c.Resources = []ResourceEntry{{Name: "untrusted", Kind: ResourceSkill, Description: "d", Path: "SKILL.md"}}
	}); got != `[]` {
		t.Fatal(got)
	}
	view, got := snapshot(func(c *Config) {
		write(filepath.Join(c.Workspace, "skills/zeta/SKILL.md"), "---\nname: zeta\ndescription: Zeta skill\ndisable-model-invocation: true\n---\nZeta secret body.")
		write(filepath.Join(c.StateDir, "skills/alpha/SKILL.md"), skillText("alpha", "GLOBAL SECRET BODY."))
		must(t, os.Chmod(c.StateDir, 0o700))
		must(t, os.Chmod(filepath.Join(c.StateDir, "skills"), 0o700))
	})
	if !jsonEqual([]byte(got), []byte(`[{"name":"alpha","description":"alpha description","model_invocable":true},{"name":"zeta","description":"Zeta skill","model_invocable":false}]`)) {
		t.Fatal(got)
	}
	all := string(mustJSON(view))
	if strings.Contains(all, "SKILL.md") || strings.Contains(all, "SECRET BODY") || strings.Contains(all, "secret body") || workspace == "" {
		t.Fatal(all)
	}
}
