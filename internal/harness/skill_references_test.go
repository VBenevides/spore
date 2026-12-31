package harness

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

const commitReference = "format-commit/references/STE_WRITING.md"

func referenceConfig(t *testing.T) Config {
	t.Helper()
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace, config.StateDir = filepath.Join(root, "work"), filepath.Join(root, "state")
	if err := os.MkdirAll(config.Workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	return config
}

func skillFile(t *testing.T, path, text string) string {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func bundledSource(t *testing.T, name string) string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join("../../skills", name, "SKILL.md"))
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

// installedCommitSkill installs format-commit in the state directory.
func installedCommitSkill(t *testing.T) (Config, string) {
	t.Helper()
	config := referenceConfig(t)
	directory := filepath.Join(config.StateDir, "skills", "format-commit")
	skillFile(t, filepath.Join(directory, "SKILL.md"), bundledSource(t, "format-commit"))
	return config, skillFile(t, filepath.Join(directory, "references", "STE_WRITING.md"), "LOCAL RULES")
}

func resourceRequest(t *testing.T, config Config, action, name string) (string, error) {
	return NewResources(config).Execute(t.Context(), jsontext.Value(`{"action":"`+action+`","name":"`+name+`"}`), nil)
}

func TestInstalledReferenceIsReadWithoutItsPath(t *testing.T) {
	config, path := installedCommitSkill(t)
	first, err := resourceRequest(t, config, "reference", commitReference)
	if err != nil || !strings.Contains(first, "LOCAL RULES") || !strings.Contains(first, `"untrusted_reference_text":true`) || strings.Contains(first, config.StateDir) {
		t.Fatal(first, err)
	}
	skillFile(t, path, "UPDATED RULES")
	second, err := resourceRequest(t, config, "reference", commitReference)
	if err != nil || !strings.Contains(second, "UPDATED RULES") {
		t.Fatal(second, err)
	}
	prompt, loaded := ExpandMentions(&config, "/skill:format-commit")
	if len(loaded) != 1 || loaded[0].References["references/STE_WRITING.md"] != "UPDATED RULES" ||
		!strings.Contains(prompt, "UPDATED RULES") || strings.Contains(prompt, config.StateDir) {
		t.Fatal(prompt)
	}
}

func TestInstalledReferencesFailClosed(t *testing.T) {
	config, path := installedCommitSkill(t)
	for _, name := range []string{
		"../" + commitReference, "format-commit/../outside.md", "format-commit/references/../../other/secret.md",
		"format-commit//etc/passwd", "format-commit/SKILL.md", "format-commit/references/MISSING.md",
	} {
		if got, err := resourceRequest(t, config, "reference", name); err == nil {
			t.Error("read", name, got)
		}
	}
	closed := func(label string) {
		t.Helper()
		if got, err := resourceRequest(t, config, "reference", commitReference); err == nil {
			t.Error("reference", label, got)
		}
		// The bundled copy must not replace a bad local one.
		if _, err := NewResources(config).InvokeManual("format-commit"); err == nil {
			t.Error("invoke", label)
		}
	}
	for label, text := range map[string]string{"too large": strings.Repeat("x", 16_001), "NUL": "\x00", "not UTF-8": "\xff"} {
		skillFile(t, path, text)
		closed(label)
	}
	skillFile(t, path, "LOCAL RULES")
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	closed("public file")
	outside := skillFile(t, filepath.Join(t.TempDir(), "STE_WRITING.md"), "PRIVATE OUTSIDE TEXT")
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, path); err != nil {
		t.Fatal(err)
	}
	closed("file link")
	if err := os.RemoveAll(filepath.Dir(path)); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Dir(outside), filepath.Dir(path)); err != nil {
		t.Fatal(err)
	}
	closed("directory link")
}

func TestInactiveSkillReferenceStaysClosed(t *testing.T) {
	config, _ := installedCommitSkill(t)
	config.Skills = map[string]SkillPreference{"format-commit": {Enabled: false, AgentVisible: true, UserVisible: true}}
	if got, err := resourceRequest(t, config, "reference", commitReference); err == nil {
		t.Fatal(got)
	}
}

func TestRequiredReferencesArriveWithoutTools(t *testing.T) {
	config := referenceConfig(t)
	config.Tools = nil
	for name, expected := range map[string]int{
		"bug-analysis": 1, "clean-agent-work": 1, "engineering-audit": 33, "format-commit": 1, "ste-writing": 1,
		"todo-planner": 1, "todo-solver": 5, "update-changelog": 2, "update-docs": 4,
	} {
		prompt, loaded := ExpandMentions(&config, "/skill:"+name)
		if len(loaded) != 1 || len(loaded[0].References) != expected || !loaded[0].UntrustedReferenceText {
			t.Error(name, len(loaded))
			continue
		}
		for path, text := range loaded[0].References {
			if text == "" || !strings.HasPrefix(path, "dependencies/") && !strings.Contains(prompt, path) {
				t.Error(name, path)
			}
		}
		if !strings.Contains(prompt, "Read it here without tool discovery") {
			t.Error(name, "no reference help")
		}
	}
}

func TestWorkspaceAndGlobalSkillPriority(t *testing.T) {
	config := referenceConfig(t)
	directory := filepath.Join(config.Workspace, "skills", "format-commit")
	skillFile(t, filepath.Join(directory, "SKILL.md"), bundledSource(t, "format-commit"))
	reference := skillFile(t, filepath.Join(directory, "references", "STE_WRITING.md"), "WORKSPACE RULES")
	loaded, err := NewResources(config).InvokeManual("format-commit")
	if err != nil || loaded.References["references/STE_WRITING.md"] != "WORKSPACE RULES" {
		t.Fatal(loaded.References, err)
	}
	if err := os.Remove(reference); err != nil {
		t.Fatal(err)
	}
	if _, err := NewResources(config).InvokeManual("format-commit"); err == nil {
		t.Fatal("restored a removed reference from the bundle")
	}

	for _, source := range []struct{ root, text string }{{config.Workspace, "WORKSPACE"}, {config.StateDir, "GLOBAL"}} {
		skillFile(t, filepath.Join(source.root, "skills", "todo-solver", "SKILL.md"),
			"---\nname: todo-solver\ndescription: x\n---\n"+source.text)
	}
	loaded, err = NewResources(config).InvokeManual("todo-solver")
	if err != nil || loaded.Text != "GLOBAL" {
		t.Fatal(loaded.Text, err)
	}
	skillFile(t, filepath.Join(config.StateDir, "skills", "todo-solver", "SKILL.md"),
		"---\nname: another-name\ndescription: Mismatched\n---\nBODY")
	if _, err := NewResources(config).InvokeManual("todo-solver"); err == nil {
		t.Fatal("restored the builtin over a mismatched local copy")
	}
	inventory, err := NewResources(config).SkillInventory()
	if err != nil {
		t.Fatal(err)
	}
	for _, skill := range inventory {
		if skill.Name == "todo-solver" && strings.Contains(skill.Description, "must match its directory") {
			return
		}
	}
	t.Fatal("the inventory hides the reason")
}
