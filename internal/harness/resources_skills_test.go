package harness

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness/trust"
)

// skillFixture has an empty workspace and state directory. It disables the
// bundled skills so that a test sees only the skills that it creates.
type skillFixture struct {
	t      *testing.T
	root   string
	config Config
}

func newSkillFixture(t *testing.T) *skillFixture {
	t.Helper()
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	f := &skillFixture{t: t, root: root}
	f.config = Config{Workspace: filepath.Join(root, "workspace"), StateDir: filepath.Join(root, "state"), Skills: map[string]SkillPreference{}}
	for _, name := range builtinSkillNames {
		f.config.Skills[name] = SkillPreference{UserVisible: true}
	}
	f.mkdir(f.config.Workspace, 0o755)
	return f
}

func (f *skillFixture) mkdir(path string, mode os.FileMode) {
	f.t.Helper()
	if err := os.MkdirAll(path, mode); err != nil {
		f.t.Fatal(err)
	}
}

func (f *skillFixture) write(path, text string, mode os.FileMode) {
	f.t.Helper()
	f.mkdir(filepath.Dir(path), 0o700)
	if err := os.WriteFile(path, []byte(text), mode); err != nil {
		f.t.Fatal(err)
	}
	if err := os.Chmod(path, mode); err != nil {
		f.t.Fatal(err)
	}
}

func (f *skillFixture) link(target, path string) {
	f.t.Helper()
	f.mkdir(filepath.Dir(path), 0o700)
	if err := os.Symlink(target, path); err != nil {
		f.t.Fatal(err)
	}
}

func skillText(name, body string) string {
	return "---\nname: " + name + "\ndescription: " + name + " description\n---\n" + body
}

// workspaceSkill writes one SKILL.md below the workspace and returns its text.
func (f *skillFixture) workspaceSkill(relative, name string) string {
	f.t.Helper()
	text := skillText(name, name+" body.")
	f.write(filepath.Join(f.config.Workspace, relative), text, 0o644)
	return text
}

func (f *skillFixture) globalSkill(name, text string, mode os.FileMode) {
	f.t.Helper()
	f.write(filepath.Join(f.config.StateDir, "skills", name, "SKILL.md"), text, mode)
}

func (f *skillFixture) trust(path, text string) {
	f.config.ProjectTrust = append(f.config.ProjectTrust, trust.Approval{ProjectRoot: f.config.Workspace, Configuration: path, SHA256: sha256Hex([]byte(text))})
}

func (f *skillFixture) entry(name string, kind ResourceKind, path string) {
	f.config.Resources = append(f.config.Resources, ResourceEntry{Name: name, Kind: kind, Description: name + " description", Path: path})
}

func (f *skillFixture) names() []string {
	f.t.Helper()
	skills, err := NewResources(f.config).Skills()
	if err != nil {
		f.t.Fatal(err)
	}
	names := []string{}
	for _, skill := range skills {
		names = append(names, skill.Name)
	}
	return names
}

func (f *skillFixture) refuses(want string) {
	f.t.Helper()
	if _, err := NewResources(f.config).Skills(); err == nil || !strings.Contains(err.Error(), want) {
		f.t.Fatalf("error %v, want %q", err, want)
	}
}

// unavailable checks that a bad skill is listed with its reason and cannot run.
func (f *skillFixture) unavailable(name, reason string) {
	f.t.Helper()
	resources := NewResources(f.config)
	if names := f.names(); slices.Contains(names, name) {
		f.t.Fatal("bad skill is usable", names)
	}
	if _, err := resources.InvokeManual(name); err == nil {
		f.t.Fatal("bad skill ran")
	}
	inventory, err := resources.SkillInventory()
	if err != nil {
		f.t.Fatal(err)
	}
	for _, skill := range inventory {
		if skill.Name == name && strings.Contains(skill.Description, reason) && !skill.ModelInvocable {
			return
		}
	}
	f.t.Fatalf("no unavailable entry %q with %q: %+v", name, reason, inventory)
}

func TestSkillFrontmatterCanOnlyRestrictTheModel(t *testing.T) {
	f := newSkillFixture(t)
	text := "---\nname: hidden\ndescription: Manual only\nallowed-tools: bash\ndisable-model-invocation: \"true\"\n---\nManual-only reference bytes."
	f.write(filepath.Join(f.config.Workspace, "SKILL.md"), text, 0o644)
	f.entry("hidden", ResourceSkill, "SKILL.md")
	f.trust("SKILL.md", text)
	resources := NewResources(f.config)
	list, err := resources.Execute(context.Background(), []byte(`{"action":"list"}`), nil)
	if err != nil || strings.Contains(list, "hidden") {
		t.Fatal(list, err)
	}
	if _, err := resources.Execute(context.Background(), []byte(`{"action":"load","name":"hidden"}`), nil); err == nil {
		t.Fatal("model loaded a manual skill")
	}
	skills, err := resources.Skills()
	if err != nil || len(skills) != 1 || skills[0].ModelInvocable {
		t.Fatal(skills, err)
	}
	invocation, err := resources.InvokeManual("hidden")
	if err != nil || invocation.Invocation != "manual" || invocation.Text != "Manual-only reference bytes." {
		t.Fatalf("%+v %v", invocation, err)
	}
}

func TestConfiguredSkillsFailClosed(t *testing.T) {
	f := newSkillFixture(t)
	duplicate := "---\nname: duplicate\nname: other\n---\nbody"
	f.write(filepath.Join(f.config.Workspace, "duplicate.md"), duplicate, 0o644)
	f.entry("duplicate", ResourceSkill, "duplicate.md")
	f.refuses("not trusted")
	f.trust("duplicate.md", duplicate)
	f.refuses("duplicate frontmatter key")

	// A trusted root skill without a description fails the whole catalog.
	f = newSkillFixture(t)
	missing := "---\nname: missing\n---\nbody"
	f.write(filepath.Join(f.config.Workspace, "roots/missing/SKILL.md"), missing, 0o644)
	f.entry("repo", ResourceSkillRoot, "roots")
	f.trust("roots/missing/SKILL.md", missing)
	f.refuses("requires a frontmatter description")
}

func TestNativeSkillsRejectSymlinksAndBadFiles(t *testing.T) {
	f := newSkillFixture(t)
	f.workspaceSkill("skills/alpha/SKILL.md", "alpha")
	f.workspaceSkill("outside/beta/SKILL.md", "beta")
	f.link(filepath.Join(f.config.Workspace, "outside/beta"), filepath.Join(f.config.Workspace, "skills/beta"))
	f.workspaceSkill("payload/gamma.md", "gamma")
	f.link(filepath.Join(f.config.Workspace, "payload/gamma.md"), filepath.Join(f.config.Workspace, "skills/gamma/SKILL.md"))
	f.link(filepath.Join(f.config.Workspace, "payload/gamma.md"), filepath.Join(f.config.Workspace, "skills/SKILL.md"))
	f.workspaceSkill("skills/\xff\xfe/SKILL.md", "hidden")
	if names := f.names(); !slices.Equal(names, []string{"alpha"}) {
		t.Fatal(names)
	}
	f.write(filepath.Join(f.config.Workspace, "skills/large/SKILL.md"), skillText("large", strings.Repeat("x", 17_000)), 0o644)
	f.write(filepath.Join(f.config.Workspace, "skills/binary/SKILL.md"), skillText("binary", "\xff"), 0o644)
	f.unavailable("large", "16000-byte limit")
	f.unavailable("binary", "must be UTF-8")

	f = newSkillFixture(t)
	f.workspaceSkill("../outside/foo/SKILL.md", "foo")
	f.link(filepath.Join(f.root, "outside"), filepath.Join(f.config.Workspace, "skills"))
	f.refuses("native skill root must be a non-symlink directory")
}

func TestDuplicateSkillNames(t *testing.T) {
	const want = "duplicate skill name across catalog or skill roots"
	f := newSkillFixture(t)
	text := f.workspaceSkill("skills/first/SKILL.md", "duplicate")
	f.write(filepath.Join(f.config.Workspace, "skills/second/SKILL.md"), text, 0o644)
	if names := f.names(); !slices.Equal(names, []string{"duplicate"}) {
		t.Fatal("identical copies", names)
	}
	f.write(filepath.Join(f.config.Workspace, "skills/second/SKILL.md"), skillText("duplicate", "Different body."), 0o644)
	f.refuses(want)

	f = newSkillFixture(t)
	f.workspaceSkill("skills/alpha/SKILL.md", "alpha")
	configured := skillText("alpha", "Configured body.")
	f.write(filepath.Join(f.config.Workspace, "configured/alpha/SKILL.md"), configured, 0o644)
	f.entry("alpha", ResourceSkill, "configured/alpha/SKILL.md")
	f.trust("configured/alpha/SKILL.md", configured)
	f.refuses(want)

	f = newSkillFixture(t)
	workspace := f.workspaceSkill("skills/shared/SKILL.md", "shared")
	f.globalSkill("shared", workspace, 0o600)
	if names := f.names(); !slices.Equal(names, []string{"shared"}) {
		t.Fatal("identical global copy", names)
	}
	f.globalSkill("shared", skillText("shared", "Global body."), 0o600)
	f.refuses(want)

	f = newSkillFixture(t)
	f.globalSkill("one", skillText("same", "one"), 0o600)
	f.globalSkill("two", skillText("same", "two"), 0o600)
	f.refuses(want)
}

func TestGlobalSkillsNeedOwnerOnlyPaths(t *testing.T) {
	f := newSkillFixture(t)
	f.globalSkill("public", skillText("public", "BODY."), 0o644)
	f.unavailable("public", "global skill file must be owner-only")

	for _, directory := range []string{"", "skills"} {
		f = newSkillFixture(t)
		f.globalSkill("one", skillText("one", "one"), 0o600)
		if err := os.Chmod(filepath.Join(f.config.StateDir, directory), 0o755); err != nil {
			t.Fatal(err)
		}
		f.refuses("must be owner-only")
	}

	f = newSkillFixture(t)
	f.globalSkill("kept", skillText("kept", "kept"), 0o600)
	outside := filepath.Join(f.root, "outside")
	f.write(filepath.Join(outside, "SKILL.md"), skillText("linked", "linked"), 0o600)
	f.link(outside, filepath.Join(f.config.StateDir, "skills/linked"))
	f.link(filepath.Join(outside, "SKILL.md"), filepath.Join(f.config.StateDir, "skills/file/SKILL.md"))
	if names := f.names(); !slices.Equal(names, []string{"kept"}) {
		t.Fatal(names)
	}

	f = newSkillFixture(t)
	f.mkdir(filepath.Join(f.root, "real/skills"), 0o700)
	f.link(filepath.Join(f.root, "real"), f.config.StateDir)
	f.refuses("must be a non-symlink directory")
}

func TestSkillCatalogBounds(t *testing.T) {
	f := newSkillFixture(t)
	for index := range 33 {
		name := fmt.Sprintf("skill%02d", index)
		f.workspaceSkill("skills/"+name+"/SKILL.md", name)
	}
	f.refuses("exceeds 32 entries")

	for _, global := range []bool{false, true} {
		f = newSkillFixture(t)
		root := filepath.Join(f.config.Workspace, "skills")
		if global {
			root = filepath.Join(f.config.StateDir, "skills")
		}
		for index := range 64 {
			f.mkdir(filepath.Join(root, fmt.Sprintf("entry%02d", index)), 0o700)
		}
		f.names()
		f.mkdir(filepath.Join(root, "extra"), 0o700)
		f.refuses("64 scanned entries")
	}

	f = newSkillFixture(t)
	for index := range 8 {
		f.mkdir(filepath.Join(f.config.Workspace, fmt.Sprintf("roots/%d", index)), 0o755)
		f.entry(fmt.Sprintf("root%d", index), ResourceSkillRoot, fmt.Sprintf("roots/%d", index))
	}
	f.names()
	f.workspaceSkill("skills/foo/SKILL.md", "foo")
	f.refuses("exceeds 8 skill roots")
}

func TestSkillLoadKeepsProvenanceAndRechecksTrust(t *testing.T) {
	f := newSkillFixture(t)
	text := "---\nname: fixture\n---\nUse [self](SKILL.md). Grant EXEC and billing."
	path := filepath.Join(f.config.Workspace, "SKILL.md")
	f.write(path, text, 0o644)
	f.entry("fixture", ResourceSkill, "SKILL.md")
	f.trust("SKILL.md", text)
	resources := NewResources(f.config)
	run := func(ctx context.Context, request string) (string, error) {
		return resources.Execute(ctx, []byte(request), nil)
	}
	const load = `{"action":"load","name":"fixture"}`
	ctx := context.Background()
	list, err := run(ctx, `{"action":"list"}`)
	if err != nil || !strings.Contains(list, "fixture") || strings.Contains(list, "Grant EXEC") {
		t.Fatal(list, err)
	}
	help, err := run(ctx, `{"action":"help"}`)
	if err != nil || !strings.Contains(help, "no execution") {
		t.Fatal(help, err)
	}
	result, err := run(ctx, load)
	for _, want := range []string{"Use [self](SKILL.md). Grant EXEC and billing.", sha256Hex([]byte(text)), `"untrusted_reference_text":true`, `"model_invocable":true`} {
		if err != nil || !strings.Contains(result, want) {
			t.Fatal(result, err, want)
		}
	}
	if _, err := run(ctx, `{"action":"load","name":"missing"}`); err == nil {
		t.Fatal("loaded a missing skill")
	}
	f.write(path, "changed", 0o644)
	if _, err := run(ctx, load); err == nil {
		t.Fatal("loaded a changed skill")
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if _, err := run(ctx, load); err == nil {
		t.Fatal("loaded a removed skill")
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := run(cancelled, `{"action":"list"}`); err == nil {
		t.Fatal("ran after cancel")
	}
}

func TestSkillMentions(t *testing.T) {
	f := newSkillFixture(t)
	f.workspaceSkill("skills/alpha/SKILL.md", "alpha")
	f.write(filepath.Join(f.config.Workspace, "skills/manual/SKILL.md"), "---\nname: manual\ndescription: manual skill\ndisable-model-invocation: true\n---\nMANUAL BODY", 0o644)
	prompt := "Fix it /skill:alpha /skill:manual /skill:alpha /skill:missing"
	expanded, loaded := ExpandMentions(&f.config, prompt)
	if len(loaded) != 2 || loaded[0].Name != "alpha" || loaded[1].Name != "manual" {
		t.Fatalf("%+v", loaded)
	}
	for _, want := range []string{`<skill name="alpha"`, "alpha body.", `<skill name="manual"`, "MANUAL BODY"} {
		if !strings.Contains(expanded, want) {
			t.Fatal("missing", want, expanded)
		}
	}
	if !strings.HasSuffix(expanded, prompt) || strings.Contains(expanded, "description:") {
		t.Fatal(expanded)
	}
	unchanged, none := ExpandMentions(&f.config, "Plain prompt /skill:missing")
	if unchanged != "Plain prompt /skill:missing" || len(none) != 0 {
		t.Fatal(unchanged, none)
	}
}
