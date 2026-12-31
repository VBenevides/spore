package main

import (
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
)

var launchFlags = []string{"--no-auto-resume", "--provider", "opencode-go", "--model", "deepseek-v4.1-flash",
	"--tools-profile", "minimal", "--no-delegate", "--act", "--no-adhd", "--backend", "none"}

var components = []string{"system_prompt", "instructions", "tools", "tool_schemas", "tool_output",
	"agent_loop", "context", "transport"}

// initialState starts the server with flags and returns the initialize state.
func initialState(t *testing.T, c *cli, flags ...string) map[string]any {
	t.Helper()
	request := `{"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}` + "\n"
	got := c.ok(c.run(request, append(append([]string{}, flags...), "--workspace", c.workspace, "--state-dir", c.state)...))
	line, _, _ := strings.Cut(got.stdout, "\n")
	reply, _ := object(t, line)["result"].(map[string]any)
	state, ok := reply["state"].(map[string]any)
	if !ok {
		t.Fatal(got)
	}
	return state
}

func backend(state map[string]any) map[string]any {
	value, _ := state["agent_backend"].(map[string]any)
	return value
}

func TestLaunchFlagsReachTheSnapshot(t *testing.T) {
	c := newCLI(t)
	state := initialState(t, c, launchFlags...)
	var tools []string
	for _, tool := range state["tools"].([]any) {
		tools = append(tools, tool.(string))
	}
	slices.Sort(tools)
	if state["provider"] != "opencode-go" || state["model"] != "deepseek-v4.1-flash" || state["mode"] != "exec" ||
		state["adhd"] != false || state["delegation"].(map[string]any)["enabled"] != false || state["auto_resumed"] != false ||
		!slices.Equal(tools, []string{"bash", "edit", "jobs", "read", "search", "service", "write"}) ||
		state["route_role"] != "primary" || state["isolation"].(map[string]any)["backend"] != "none" ||
		state["isolation"].(map[string]any)["filesystem"] != false {
		t.Fatal(state["provider"], state["model"], state["mode"], tools, state["route_role"], state["isolation"])
	}
	for _, part := range append([]string{"preset"}, components...) {
		if backend(state)[part] != "spore-regular" {
			t.Fatal(part, backend(state))
		}
	}
	journal := read(harness.SessionPath(c.state, state["session"].(string)))
	first, _, _ := strings.Cut(journal, "\n")
	entry, _ := object(t, first)["entry"].(map[string]any)
	if entry["type"] != "session" || entry["workspace"] != c.workspace || backend(entry)["preset"] != "spore-regular" {
		t.Fatal(first)
	}
}

func TestSlimPresetAndLegacyAliasNeedNoSDK(t *testing.T) {
	missing := "/definitely/not/an/installed/pi-sdk"
	for _, preset := range []string{"spore-slim", "pi-rewrite", "pi-native"} {
		for _, sdk := range []string{"", missing} {
			flags := append(slices.Clone(launchFlags), "--agent-backend", preset, "--provider", "commandcode")
			if sdk != "" {
				flags = append(flags, "--pi-sdk", sdk)
			}
			state := initialState(t, newCLI(t), flags...)
			agent := backend(state)
			for _, part := range append([]string{"preset"}, components...) {
				want := "spore-slim"
				if part == "tool_output" {
					want = "spore-regular"
				}
				if agent[part] != want {
					t.Fatal(preset, part, agent)
				}
			}
			contract, _ := agent["pi_contract_sha256"].(string)
			source, _ := agent["host_source_sha256"].(string)
			if agent["pi_version"] != "1.10.0" || agent["node_required"] != false || agent["pi_sdk_ignored"] != (sdk != "") ||
				len(contract) != 64 || len(source) != 64 || state["model"] != "deepseek-v4.1-flash" {
				t.Fatal(preset, sdk, agent)
			}
		}
	}
}

func TestExplicitSlimOutputReachesTheSnapshot(t *testing.T) {
	flags := append(slices.Clone(launchFlags), "--agent-backend", "spore-slim", "--tool-output-source", "spore-slim")
	agent := backend(initialState(t, newCLI(t), flags...))
	for _, part := range append([]string{"preset"}, components...) {
		if agent[part] != "spore-slim" {
			t.Fatal(part, agent)
		}
	}
}

func TestComponentSourcesOverrideThePresetInAnyOrder(t *testing.T) {
	regular := make([]string, 0, 16)
	for _, part := range components {
		regular = append(regular, "--"+strings.ReplaceAll(part, "_", "-")+"-source", "spore-regular")
	}
	for _, preset := range []string{"spore-slim", "pi-native"} {
		for _, first := range []bool{true, false} {
			flags := slices.Clone(launchFlags)
			if first {
				flags = append(append(flags, "--agent-backend", preset), regular...)
			} else {
				flags = append(append(flags, regular...), "--agent-backend", preset)
			}
			agent := backend(initialState(t, newCLI(t), flags...))
			if agent["preset"] != "spore-slim" {
				t.Fatal(preset, first, agent)
			}
			for _, part := range components {
				if agent[part] != "spore-regular" {
					t.Fatal(preset, first, part, agent)
				}
			}
		}
	}
}

func TestPermissionPresetsAndThinkingLevels(t *testing.T) {
	for flags, want := range map[string]map[string]any{
		"--permission-mode strict":                        {"mode": "exec", "permission_mode": "strict", "approval_policy": "strict"},
		"--permission-mode guarded":                       {"mode": "exec", "permission_mode": "guarded", "approval_policy": "lax"},
		"--permission-mode permissive":                    {"mode": "exec", "permission_mode": "permissive", "approval_policy": "off"},
		"--permission-mode yolo":                          {"mode": "exec", "permission_mode": "yolo", "approval_policy": "off"},
		"--approval-policy strict":                        {"approval_policy": "strict"},
		"--approval-policy off":                           {"approval_policy": "off"},
		"--permission-mode yolo --approval-policy strict": {"approval_policy": "strict"},
		"--model gpt-6-luna --thinking-level max":         {"provider": nil, "reasoning_effort": "max"},
		"--model gpt-6-luna --thinking-level none":        {"provider": nil, "reasoning_effort": "none"},
	} {
		base := []string{"--backend", "none", "--no-delegate", "--no-auto-resume"}
		state := initialState(t, newCLI(t), append(base, strings.Fields(flags)...)...)
		for key, value := range want {
			if state[key] != value {
				t.Error(flags, key, state[key], "want", value)
			}
		}
	}
}

func TestInvalidLaunchFlagsUseFixedErrors(t *testing.T) {
	c := newCLI(t)
	for flags, message := range map[string]string{
		"--approval-policy guarded": "approval policy must be off, lax, or strict",
		"--permission-mode unsafe":  "permission mode must be strict, guarded, permissive, or yolo",
		"--thinking-level ultra":    "thinking level must be none, minimal, low, medium, high, xhigh, or max",
		"--tools-profile custom":    "tools profile must be default or minimal",
		"--agent-backend typo":      "component source",
		"--agent-loop-source typo":  "component source",
	} {
		c.fails(c.at(strings.Fields(flags)...), message)
	}
}

func TestHelpAndVersionNameTheLaunchFlags(t *testing.T) {
	c := newCLI(t)
	help := c.ok(c.run("", "--help"))
	text := help.stdout + help.stderr
	wants := []string{"--agent-backend spore-regular|spore-slim", "--backend bubblewrap|none|docker|podman",
		"--clean-env", "--sandbox-ssh-agent|--no-sandbox-ssh-agent", "read, search, write, edit, bash, jobs, service",
		"--tools-profile default|minimal", "--permission-mode strict|guarded|permissive|yolo",
		"--approval-policy off|lax|strict", "--adhd|--no-adhd", "--thinking-level none|minimal|low|medium|high|xhigh|max"}
	for _, part := range components {
		wants = append(wants, "--"+strings.ReplaceAll(part, "_", "-")+"-source spore-regular|spore-slim")
	}
	for _, want := range wants {
		if !strings.Contains(text, want) {
			t.Error("missing from help:", want)
		}
	}
	version := c.ok(c.run("", "--version"))
	number := strings.TrimSpace(read(filepath.Join("..", "..", "VERSION")))
	if got := version.stdout + version.stderr; !strings.HasPrefix(got, "spore-server ") || !strings.Contains(got, number) {
		t.Fatal(got)
	}
}

func TestSavedBackendReplacesTheLaunchFlagsOnRestart(t *testing.T) {
	c := newCLI(t)
	flags := []string{"--backend", "none", "--no-delegate", "--agent-backend", "spore-regular",
		"--tools-source", "spore-regular", "--workspace", c.workspace, "--state-dir", c.state}
	c.env = nil
	s := c.start(flags...)
	s.send("settings", "get_settings", "")
	settings, _ := s.response("settings")["result"].(map[string]any)
	s.send("apply", "apply_settings", fmt.Sprintf(`{"revision":%v,"changes":{"agent_backend":"spore-slim"}}`, settings["revision"]))
	s.until(func(message map[string]any) bool {
		params, _ := message["params"].(map[string]any)
		return params["event"] == "restarted"
	})
	s.send("again", "initialize", `{"version":1}`)
	result, _ := s.response("again")["result"].(map[string]any)
	state, _ := result["state"].(map[string]any)
	for _, part := range append([]string{"preset"}, components...) {
		if backend(state)[part] != "spore-slim" {
			t.Fatal(part, backend(state))
		}
	}
	s.stop()
}

func TestSavedSSHAgentReplacesTheLaunchFlagOnRestart(t *testing.T) {
	for _, enabled := range []bool{true, false} {
		c := newCLI(t)
		flag := map[bool]string{true: "--no-sandbox-ssh-agent", false: "--sandbox-ssh-agent"}[enabled]
		s := c.start("--backend", "none", "--no-delegate", flag, "--workspace", c.workspace, "--state-dir", c.state)
		session := ""
		settings := func(id string) (any, any) {
			s.send(id, "get_settings", "")
			reply, _ := s.response(id)["result"].(map[string]any)
			for _, row := range reply["entries"].([]any) {
				if entry := row.(map[string]any); entry["key"] == "sandbox_ssh_agent" {
					return reply["revision"], entry["value"]
				}
			}
			t.Fatal(reply)
			return nil, nil
		}
		initialize := func(id string) string {
			s.send(id, "initialize", `{"version":1}`)
			reply, _ := s.response(id)["result"].(map[string]any)
			state, _ := reply["state"].(map[string]any)
			return state["session"].(string)
		}
		s.send("state", "state", "")
		state, _ := s.response("state")["result"].(map[string]any)
		session, _ = state["session"].(string)
		revision, value := settings("before")
		if value != !enabled {
			t.Fatal(flag, value)
		}
		s.send("apply", "apply_settings", fmt.Sprintf(`{"revision":%v,"changes":{"sandbox_ssh_agent":%v}}`, revision, enabled))
		s.until(func(message map[string]any) bool {
			params, _ := message["params"].(map[string]any)
			return params["event"] == "restarted"
		})
		if got := initialize("again"); got != session {
			t.Fatal("the restart left the session", got, session)
		}
		if _, value := settings("after"); value != enabled {
			t.Fatal(flag, "still applies after the restart", value)
		}
		s.stop()
	}
}
