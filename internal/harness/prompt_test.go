package harness

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
)

func promptFixture(t *testing.T) Config {
	t.Helper()
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace = filepath.Join(root, "work")
	config.StateDir = filepath.Join(root, "state")
	config.Backend = "none"
	for _, dir := range []string{config.Workspace, config.StateDir, AgentDir(&config)} {
		if err := os.MkdirAll(dir, 0700); err != nil {
			t.Fatal(err)
		}
	}
	return config
}

func TestPromptOverridesAndDisplayRedaction(t *testing.T) {
	config := promptFixture(t)
	token := "test-credential-value"
	override := "custom base {workspace}\napi_key=" + token
	if err := os.WriteFile(SystemOverridePath(&config), []byte(override), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(AgentInstructionsPath(&config), []byte("host guidance"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := SetCustomization(&config, "user preference"); err != nil {
		t.Fatal(err)
	}
	system, err := SystemWithSnapshot(&config, "<project>fixed</project>")
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(system, token) || strings.Contains(system, BaseTemplate) || !strings.Contains(system, config.Workspace) {
		t.Fatalf("wrong live system %q", system)
	}
	if strings.Index(system, "user preference") > strings.Index(system, "host guidance") {
		t.Fatal("section order")
	}
	view, err := PromptInspection(&config)
	if err != nil {
		t.Fatal(err)
	}
	if !view.Redacted || strings.Contains(view.System, token) || !strings.Contains(view.System, "[REDACTED]") {
		t.Fatalf("unsafe display %#v", view)
	}
	data, err := os.ReadFile(SystemOverridePath(&config))
	if err != nil || string(data) != override {
		t.Fatal("inspection modified original")
	}
	if err := os.WriteFile(SystemOverridePath(&config), nil, 0600); err != nil {
		t.Fatal(err)
	}
	empty, err := SystemWithSnapshot(&config, "")
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(empty, "You are Spore") {
		t.Fatal("empty override fell back to native base")
	}
}

func TestPromptFilesFailClosed(t *testing.T) {
	for _, kind := range []string{"symlink", "directory", "public", "nul", "invalid utf8", "oversize"} {
		t.Run(kind, func(t *testing.T) {
			config := promptFixture(t)
			path := SystemOverridePath(&config)
			switch kind {
			case "symlink":
				target := filepath.Join(config.StateDir, "target")
				if err := os.WriteFile(target, []byte("unsafe"), 0600); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(target, path); err != nil {
					t.Fatal(err)
				}
			case "directory":
				if err := os.Mkdir(path, 0700); err != nil {
					t.Fatal(err)
				}
			default:
				data := []byte("text")
				mode := os.FileMode(0600)
				switch kind {
				case "public":
					mode = 0644
				case "nul":
					data = []byte{0}
				case "invalid utf8":
					data = []byte{255}
				case "oversize":
					data = make([]byte, MaxAgentBytes+1)
				}
				if err := os.WriteFile(path, data, mode); err != nil {
					t.Fatal(err)
				}
			}
			if _, err := SystemWithSnapshot(&config, ""); err == nil {
				t.Fatal("unsafe prompt accepted")
			}
		})
	}
}

func TestPromptStablePrefixAndSlimComposition(t *testing.T) {
	config := promptFixture(t)
	first, err := SystemWithSnapshot(&config, "<project>fixed</project>")
	if err != nil {
		t.Fatal(err)
	}
	config.ADHD = true
	second, err := SystemWithSnapshot(&config, "<project>fixed</project>")
	if err != nil {
		t.Fatal(err)
	}
	if second != first+"\n\n"+ADHDRules {
		t.Fatal("ADHD rewrote cached prefix")
	}
	config.AgentBackend.Preset = agent.SourceSlim
	slim, err := SystemWithSnapshot(&config, "MUST NOT APPEAR")
	if err != nil {
		t.Fatal(err)
	}
	native, err := NativeFullPrompt(&config)
	if err != nil {
		t.Fatal(err)
	}
	if slim != native+FactualGuidance {
		t.Fatal("slim composition changed beyond shared host guidance")
	}
}

func TestProjectSnapshotIgnoreAndSafeNames(t *testing.T) {
	config := promptFixture(t)
	for path, text := range map[string]string{".gitignore": "ignored\n", "visible.go": "contents must not appear", "ignored": "hidden", "bad\nname": "hidden", "target/artifact": "hidden", ".hidden": "included"} {
		path = filepath.Join(config.Workspace, path)
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(text), 0600); err != nil {
			t.Fatal(err)
		}
	}
	snapshot := ProjectSnapshot(config.Workspace)
	if !strings.Contains(snapshot, "- visible.go\n") || !strings.Contains(snapshot, "- .hidden\n") {
		t.Fatal(snapshot)
	}
	for _, hidden := range []string{"contents must not appear", "- ignored\n", "bad\nname", "artifact"} {
		if strings.Contains(snapshot, hidden) {
			t.Fatalf("unsafe snapshot %q", snapshot)
		}
	}
	if err := os.WriteFile(filepath.Join(config.Workspace, "later"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	if ProjectSnapshot(config.Workspace) != snapshot {
		t.Fatal("cached session snapshot changed")
	}
}

func TestPromptRedactionPatterns(t *testing.T) {
	for input, want := range map[string]string{
		"password='secret value'":      "password='[REDACTED]'",
		"Bearer abcdefghijkl":          "Bearer [REDACTED]",
		"prefix sk-abcdefghijk suffix": "prefix [REDACTED] suffix",
		"-----BEGIN PRIVATE KEY-----\nbody\n-----END PRIVATE KEY-----\n": "[REDACTED PRIVATE KEY]\n",
		"normal text\n": "normal text\n",
	} {
		if got := RedactPrompt(input); got != want {
			t.Errorf("%q: got %q want %q", input, got, want)
		}
	}
}

func TestPromptCustomizationBounds(t *testing.T) {
	config := promptFixture(t)
	if found, err := ResetCustomization(&config); found || err != nil {
		t.Fatal("reset of a missing file", found, err)
	}
	for _, text := range []string{strings.Repeat("x", MaxCustomBytes+1), "a\x00b"} {
		if SetCustomization(&config, text) == nil {
			t.Fatal("accepted invalid customization")
		}
	}
	if err := SetCustomization(&config, "kept preference"); err != nil {
		t.Fatal(err)
	}
	system, err := SystemWithSnapshot(&config, "")
	if err != nil || !strings.Contains(system, "kept preference") {
		t.Fatal(system, err)
	}
	if info, err := os.Stat(CustomizationPath(&config)); err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal(info, err)
	}
	// Empty text removes the file.
	if err := SetCustomization(&config, ""); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Lstat(CustomizationPath(&config)); !os.IsNotExist(err) {
		t.Fatal("file remains", err)
	}
	// A link is rejected and its target is not read.
	target := filepath.Join(config.Workspace, "target")
	if err := os.WriteFile(target, []byte("linked text"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, CustomizationPath(&config)); err != nil {
		t.Fatal(err)
	}
	if system, err := SystemWithSnapshot(&config, ""); err == nil || strings.Contains(system, "linked text") {
		t.Fatal("followed the link", err)
	}
	if SetCustomization(&config, "new") == nil {
		t.Fatal("wrote through a link")
	}
}

func TestEveryPromptOverrideFileFailsClosed(t *testing.T) {
	for _, pathOf := range []func(*Config) string{AppendSystemPath, AgentInstructionsPath} {
		for _, data := range [][]byte{{0}, {255}, make([]byte, MaxAgentBytes+1)} {
			config := promptFixture(t)
			if err := os.WriteFile(pathOf(&config), data, 0o600); err != nil {
				t.Fatal(err)
			}
			if _, err := SystemWithSnapshot(&config, ""); err == nil {
				t.Fatal("accepted", pathOf(&config), len(data))
			}
		}
		config := promptFixture(t)
		if err := os.WriteFile(pathOf(&config), []byte("public"), 0o644); err != nil {
			t.Fatal(err)
		}
		if _, err := SystemWithSnapshot(&config, ""); err == nil {
			t.Fatal("accepted a public file", pathOf(&config))
		}
	}
}

func TestProjectSnapshotBounds(t *testing.T) {
	if snapshot := ProjectSnapshot(filepath.Join(t.TempDir(), "missing")); snapshot != "" {
		t.Fatal(snapshot)
	}
	write := func(root string, names []string) {
		t.Helper()
		for _, name := range names {
			path := filepath.Join(root, name)
			if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(path, nil, 0o600); err != nil {
				t.Fatal(err)
			}
		}
	}
	// A large nested workspace lists folder counts in order, without files.
	nested := t.TempDir()
	names := []string{}
	for index := range snapshotFileLimit + 1 {
		names = append(names, fmt.Sprintf("b/%04d", index))
	}
	write(nested, append(names, "a/one"))
	snapshot := ProjectSnapshot(nested)
	want := fmt.Sprintf("- a/ (1 files)\n- b/ (%d files)\n</project>", snapshotFileLimit+1)
	if !strings.HasSuffix(snapshot, want) || strings.Contains(snapshot, "0000") {
		t.Fatal(snapshot)
	}
	// A large flat workspace lists the first files in order and says so.
	flat := t.TempDir()
	names = names[:0]
	for index := range snapshotFileLimit + 1 {
		names = append(names, fmt.Sprintf("f%04d", index))
	}
	write(flat, names)
	snapshot = ProjectSnapshot(flat)
	note := fmt.Sprintf("Showing the first %d of %d files", snapshotFileLimit, snapshotFileLimit+1)
	if !strings.Contains(snapshot, note) || !strings.Contains(snapshot, "- f0000\n") || strings.Contains(snapshot, names[snapshotFileLimit]) {
		t.Fatal(snapshot)
	}
}
