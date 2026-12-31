package harness

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/testutil"
)

type harnessOracle struct {
	command *exec.Cmd
	input   interface{ Write([]byte) (int, error) }
	output  *bufio.Reader
}

func startHarnessOracle(t *testing.T) *harnessOracle {
	t.Helper()
	helper := os.Getenv("SPORE_RUST_HARNESS_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_HARNESS_HELPER to the Rust harness oracle")
	}
	command := exec.Command(helper)
	input, err := command.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	output, err := command.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	command.Stderr = os.Stderr
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		testutil.Close(t, input)
		testutil.Check(t, command.Process.Kill())
		// Discarded on purpose: Wait reports the kill.
		_ = command.Wait()
	})
	return &harnessOracle{command, input, bufio.NewReader(output)}
}
func (o *harnessOracle) exchange(t *testing.T, input any) jsontext.Value {
	t.Helper()
	if _, err := o.input.Write(append(mustJSON(input), '\n')); err != nil {
		t.Fatal(err)
	}
	line, err := o.output.ReadBytes('\n')
	if err != nil {
		t.Fatal(err)
	}
	return jsontext.Value(line)
}

func TestPromptCompositionMatchesRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	for i := 0; i < 16; i++ {
		t.Run(fmt.Sprint(i), func(t *testing.T) {
			config := promptFixture(t)
			for path, text := range map[string]string{
				".gitignore": "ignored\n*.tmp\n",
				".ignore":    "!visible.tmp\n",
				"visible.go": "data", "visible.tmp": "data", "..visible": "data",
				"ignored": "data", "hidden.tmp": "data", "nested/visible.go": "data",
				"target/artifact": "data", "nested/.ignore": "local\n", "nested/local": "data",
			} {
				path = filepath.Join(config.Workspace, path)
				if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(path, []byte(text), 0600); err != nil {
					t.Fatal(err)
				}
			}
			config.ADHD = i%2 == 1
			if i%4 >= 2 {
				config.AgentBackend.Preset = agent.SourceSlim
			}
			if i >= 8 {
				source := agent.SourceSlim
				config.AgentBackend = agent.Composition{Instructions: &source}
			}
			if i%8 >= 4 {
				for path, text := range map[string]string{SystemOverridePath(&config): "base at {workspace}", AppendSystemPath(&config): "append", AgentInstructionsPath(&config): "project guidance"} {
					if err := os.WriteFile(path, []byte(text), 0600); err != nil {
						t.Fatal(err)
					}
				}
				if err := SetCustomization(&config, "customization"); err != nil {
					t.Fatal(err)
				}
			}
			expected := oracle.exchange(t, map[string]any{"op": "prompt", "config": config})
			var want map[string]string
			if err := json.Unmarshal(expected, &want); err != nil {
				t.Fatal(err)
			}
			if want["error"] != "" {
				t.Fatal(want["error"])
			}
			system, err := SystemPrompt(&config)
			if err != nil {
				t.Fatal(err)
			}
			child, err := ChildSystemPrompt(&config)
			if err != nil {
				t.Fatal(err)
			}
			instructions, err := LoadInstructions(&config)
			if err != nil {
				t.Fatal(err)
			}
			got := map[string]string{"system": system, "child": child, "side": SideSystem(&config), "base": BasePrompt(&config), "instructions": instructions}
			for key, value := range got {
				if value != want[key] {
					offset := 0
					for offset < min(len(value), len(want[key])) && value[offset] == want[key][offset] {
						offset++
					}
					t.Errorf("%s differs at byte %d: Go %q Rust %q", key, offset, value[max(0, offset-40):min(len(value), offset+100)], want[key][max(0, offset-40):min(len(want[key]), offset+100)])
				}
			}
		})
	}
}

func TestPromptRedactionAndRequestTextMatchRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	cases := []string{"normal text", "# Bug report: Broken picker", "## Title\nNew picker", "password='secret value'", "Bearer abcdefghijkl", "prefix sk-abcdefghijk suffix", "-----BEGIN PRIVATE KEY-----\nbody\n-----END PRIVATE KEY-----\n", "héllo 世界 ok", "api_key: abcdefghijkl", "Title: feature request: Add   picker", "\x01\t\r\n", strings.Repeat("écrash🙂 ", 20)}
	for _, text := range cases {
		var expected string
		if err := json.Unmarshal(oracle.exchange(t, map[string]any{"op": "redact", "text": text}), &expected); err != nil {
			t.Fatal(err)
		}
		if got := RedactPrompt(text); got != expected {
			t.Errorf("redaction %q got %q Rust %q", text, got, expected)
		}
		var want map[string]jsontext.Value
		if err := json.Unmarshal(oracle.exchange(t, map[string]any{"op": "request", "text": text}), &want); err != nil {
			t.Fatal(err)
		}
		got := map[string]jsontext.Value{"slug": mustJSON(Slug(text)), "title": mustJSON(ExtractTitle(text)), "kind": mustJSON(DetectRequestKind(text).Label())}
		if !jsonEqual(mustJSON(got), mustJSON(want)) {
			t.Errorf("request %q Go %s Rust %s", text, mustJSON(got), mustJSON(want))
		}
	}
}
