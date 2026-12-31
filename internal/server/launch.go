package server

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"slices"
	"strconv"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const invalidProviderName = "provider must be openai, openai-compatible, oapi_{name}, anthropic, codex, claude, commandcode, commandcode-sub, opencode, or opencode-go"

// Launch is one command line.
type Launch struct {
	Options MaintenanceOptions
	// ReadOnlyReason forces read-only host inspection. Startup sets it when
	// only a read-only host can run.
	ReadOnlyReason *string
	args           []string
}

// launchParse holds the values that the flags select for one load.
type launchParse struct {
	options     MaintenanceOptions
	overrides   harness.Overrides
	profile     *harness.Profile
	environment map[string]string
	readOnly    bool
}

// NewLaunch parses the command line.
func NewLaunch(args []string) (*Launch, error) {
	launch := &Launch{args: args}
	config := harness.DefaultConfig()
	parsed, err := parseArguments(args, &config)
	if err != nil {
		return nil, err
	}
	launch.Options = parsed.options
	if parsed.readOnly {
		reason := "started with --read-only-host"
		launch.ReadOnlyReason = &reason
		launch.Options.ReadOnly = true
	}
	return launch, nil
}

// optionValue returns the last value of flag.
func optionValue(args []string, flag string) (string, bool) {
	for index := len(args) - 2; index >= 0; index-- {
		if args[index] == flag {
			return args[index+1], true
		}
	}
	return "", false
}

// Load reads the saved configuration and applies the flags. A restart calls it
// again, so that saved changes take effect.
func (l *Launch) Load() (harness.Config, error) {
	config := harness.DefaultConfig()
	stateDir, explicitState := optionValue(l.args, "--state-dir")
	if explicitState {
		config.StateDir = stateDir
	}
	// Loading clamps each saved thinking level to its model's levels, so the
	// stored catalog additions must be known first.
	harness.ApplyModelCatalog(config.StateDir)
	workspace := config.Workspace
	if path, explicit := optionValue(l.args, "--config"); explicit {
		loaded, err := harness.LoadConfig(path)
		if err != nil {
			return config, err
		}
		config = loaded
	} else {
		saved := harness.ConfigPath(config.StateDir)
		if info, err := os.Stat(saved); err == nil && info.Mode().IsRegular() {
			loaded, err := harness.LoadConfig(saved)
			if err != nil {
				return config, err
			}
			config = loaded
		}
		// The saved default follows the directory that Spore starts in.
		config.Workspace = workspace
	}
	parsed, err := parseArguments(l.args, &config)
	if err != nil {
		return config, err
	}
	if err := applyShellEnvironment(&config, parsed.environment); err != nil {
		return config, err
	}
	l.finalize(&config, parsed)
	return config, config.Validate()
}

// ApplyDefaults applies the saved settings. Explicit flags and a forced
// read-only posture still win.
func (l *Launch) ApplyDefaults(config *harness.Config) error {
	if err := harness.ApplyDefaults(config, l.args); err != nil {
		return err
	}
	scratch := *config
	scratch.Roles = map[string]harness.RoleRoute{}
	parsed, err := parseArguments(l.args, &scratch)
	if err != nil {
		return err
	}
	parsed.overrides.Apply(config)
	l.finalize(config, parsed)
	return config.Validate()
}

func (l *Launch) finalize(config *harness.Config, parsed launchParse) {
	if parsed.profile != nil {
		parsed.profile.Apply(config, parsed.overrides)
	}
	if l.ReadOnlyReason != nil {
		config.ForceReadOnlyHost(*l.ReadOnlyReason)
	}
}

// Replace drops the launch flags that a saved setting replaces and adds flags
// for the saved value. Without this, a restart keeps the old launch value.
func (l *Launch) Replace(saved map[string]jsontext.Value) {
	var enabled bool
	var preset string
	ssh := json.Unmarshal(saved["sandbox_ssh_agent"], &enabled) == nil
	backend := json.Unmarshal(saved["agent_backend"], &preset) == nil && preset != ""
	if !ssh && !backend {
		return
	}
	args := []string{}
	for index := 0; index < len(l.args); index++ {
		flag := l.args[index]
		if ssh && (flag == "--sandbox-ssh-agent" || flag == "--no-sandbox-ssh-agent") {
			continue
		}
		if backend && slices.Contains(backendFlags, flag) {
			index++
			continue
		}
		args = append(args, flag)
	}
	if ssh {
		flag := "--sandbox-ssh-agent"
		if !enabled {
			flag = "--no-sandbox-ssh-agent"
		}
		args = append(args, flag)
	}
	if backend {
		// A configuration file can also override single components.
		for _, flag := range backendFlags {
			if flag != "--pi-sdk" {
				args = append(args, flag, preset)
			}
		}
	}
	l.args = args
}

var backendFlags = []string{"--agent-backend", "--pi-sdk", "--system-prompt-source", "--instructions-source",
	"--tools-source", "--tool-schemas-source", "--tool-output-source", "--agent-loop-source",
	"--context-source", "--transport-source"}

// ReadOnlyFallback reports why a startup failure can retry as a read-only host.
func (l *Launch) ReadOnlyFallback(failure error) bool {
	if l.ReadOnlyReason != nil || failure == nil {
		return false
	}
	var reason string
	switch {
	case failure.Error() == "state and credentials cannot be inside mounted project roots":
		reason = "the state directory is inside the inspected workspace"
	case strings.Contains(failure.Error(), "secret-path scan exceeds"):
		reason = "the sandbox scan exceeded the 1,000,000-entry limit"
	default:
		return false
	}
	l.ReadOnlyReason = &reason
	return true
}

// subcommand consumes a leading maintenance command.
func subcommand(args []string, options *MaintenanceOptions) (int, error) {
	if len(args) == 0 {
		return 0, nil
	}
	operand := func(index int) bool { return len(args) > index && !strings.HasPrefix(args[index], "--") }
	count := 0
	switch args[0] {
	case "goal":
		count = 1
		for count < 3 && operand(count) {
			count++
		}
	case "catalog":
		count = 1
	case "prompt":
		if len(args) < 2 {
			return 0, errors.New("prompt needs show, set FILE, or reset")
		}
		switch args[1] {
		case "show", "reset":
			count = 2
		case "set":
			if !operand(2) {
				return 0, errors.New("prompt set needs a FILE")
			}
			count = 3
		default:
			return 0, fmt.Errorf("unknown prompt command %s; use show, set FILE, or reset", args[1])
		}
	case "inspect", "reconcile", "branch":
		if len(args) < 2 {
			return 0, errors.New("recovery command needs a session identity")
		}
		count = 2
	case "login", "logout", "key", "accounts", "models":
		if len(args) < 2 {
			return 0, errors.New("authentication command needs a provider")
		}
		if _, ok := models.ParseKind(args[1]); !ok {
			return 0, errors.New(invalidProviderName)
		}
		count = 2
	}
	options.Positionals = slices.Clone(args[:count])
	return count, nil
}

func parseArguments(args []string, config *harness.Config) (launchParse, error) {
	parsed := launchParse{environment: map[string]string{}}
	index, err := subcommand(args, &parsed.options)
	if err != nil {
		return parsed, err
	}
	for index < len(args) {
		flag := args[index]
		if parseSwitch(flag, config, &parsed) {
			index++
			continue
		}
		if index+1 >= len(args) {
			return parsed, errors.New("option requires a value")
		}
		if err := parseValued(flag, args[index+1], config, &parsed); err != nil {
			return parsed, err
		}
		index += 2
	}
	return parsed, nil
}

// parseSwitch applies a flag that takes no value.
func parseSwitch(flag string, config *harness.Config, parsed *launchParse) bool {
	enabled := !strings.HasPrefix(flag, "--no-")
	switch flag {
	case "--exec", "--plan", "--act", "--ask":
		mode := policy.ModePlan
		if flag == "--exec" || flag == "--act" {
			mode = policy.ModeExec
		}
		config.Mode, parsed.overrides.Mode = mode, &mode
	case "--delegate", "--no-delegate":
		config.DelegationEnabled, parsed.overrides.DelegationEnabled = enabled, &enabled
	case "--clean-env":
		config.CleanEnvironment = true
	case "--sandbox-ssh-agent", "--no-sandbox-ssh-agent":
		config.SandboxSSHAgent = enabled
	case "--read-only-host":
		parsed.readOnly = true
	case "--refresh":
		parsed.options.Refresh = true
	case "--auto-resume", "--no-auto-resume":
		config.AutoResume = enabled
	case "--interactive-resume":
		// The terminal interface adds this to launches without a session choice.
		config.AutoResume = config.InteractiveResume == nil || *config.InteractiveResume
	case "--adhd", "--no-adhd":
		config.ADHD = enabled
	case "--reasoning-trace", "--no-reasoning-trace":
		config.ReasoningTrace = enabled
	case "--advisor", "--no-advisor":
		config.Advisor.Enabled = enabled
	default:
		return false
	}
	return true
}

func parseValued(flag, value string, config *harness.Config, parsed *launchParse) error {
	options := &parsed.options
	var failure error
	number := func(name string, bits int) uint64 {
		parsedValue, err := strconv.ParseUint(strings.TrimPrefix(value, "+"), 10, bits)
		if err != nil {
			failure = errors.New(name + " must be a non-negative integer")
		}
		return parsedValue
	}
	source := func() *agent.Source {
		selected, err := agent.ParseSource(value)
		failure = err
		return &selected
	}
	text := &value
	switch flag {
	case "--config":
	case "--expected-records":
		options.Expected = ptr(number(flag, 64))
	case "--page":
		options.Page = ptr(max(number(flag, 64), 1))
	case "--name":
		options.Name = text
	case "--prompt-id":
		options.PromptID = ptr(number(flag, 64))
	case "--tool-call":
		options.ToolCall = text
	case "--decision":
		if value != "completed" && value != "not-run" {
			return errors.New("decision must be completed or not-run")
		}
		options.Decision = text
	case "--evidence":
		options.Evidence = text
	case "--select":
		options.Select = text
	case "--remove":
		options.Remove = text
	case "--method":
		options.Method = text
	case "--tokens":
		options.Tokens = ptr(number(flag, 64))
	case "--retries":
		options.Retries = ptr(uint32(number(flag, 32)))
	case "--resume":
		options.Resume = text
	case "--session":
		options.Session = text
	case "--provider":
		kind, ok := models.ParseKind(value)
		if !ok {
			return errors.New(invalidProviderName)
		}
		// The URL of a compatible endpoint never serves another provider.
		if config.Provider != nil && *config.Provider != kind && compatibleProvider(*config.Provider) {
			config.Endpoint = nil
		}
		config.Provider = &kind
	case "--model":
		config.Model = text
	case "--thinking-level":
		var effort models.ReasoningEffort
		if effort.UnmarshalText([]byte(value)) != nil {
			return errors.New("thinking level must be none, minimal, low, medium, high, xhigh, or max")
		}
		config.ReasoningEffort = &effort
	case "--role":
		name, route, found := strings.Cut(value, "=")
		if !found {
			return errors.New("model role assignment must be ROLE=provider/model")
		}
		role, err := harness.ParseRole(name)
		if err != nil {
			return err
		}
		selected, err := harness.ParseRoleRoute(route)
		if err != nil {
			return err
		}
		if config.Roles == nil {
			config.Roles = map[string]harness.RoleRoute{}
		}
		config.Roles[string(role)] = selected
	case "--prewalk":
		config.Prewalk, failure = harness.ParsePrewalk(value)
	case "--prewalk-into":
		config.PrewalkInto, failure = harness.ParseRole(value)
	case "--advisor-role":
		config.Advisor.Role, failure = harness.ParseRole(value)
	case "--container-image":
		config.ContainerImage = text
	case "--workspace":
		config.Workspace = value
	case "--backend":
		config.Backend, parsed.overrides.Backend = value, text
	case "--agent-backend":
		config.AgentBackend.Preset = *source()
	case "--pi-sdk":
		config.AgentBackend.PiSDK = text
	case "--system-prompt-source":
		config.AgentBackend.SystemPrompt = source()
	case "--instructions-source":
		config.AgentBackend.Instructions = source()
	case "--tools-source":
		config.AgentBackend.Tools = source()
	case "--tool-schemas-source":
		config.AgentBackend.ToolSchemas = source()
	case "--tool-output-source":
		config.AgentBackend.ToolOutput = source()
	case "--agent-loop-source":
		config.AgentBackend.AgentLoop = source()
	case "--context-source":
		config.AgentBackend.Context = source()
	case "--transport-source":
		config.AgentBackend.Transport = source()
	case "--profile":
		profile, err := harness.ParseProfile(value)
		parsed.profile, failure = &profile, err
	case "--permission-mode":
		mode, err := policy.ParsePermissionMode(value)
		config.PermissionMode, failure = &mode, err
	case "--approval-policy":
		mode, ok := policy.ParseApprovalMode(value)
		if !ok {
			return errors.New("approval policy must be off, lax, or strict")
		}
		config.ApprovalPolicy = &mode
	case "--tools-profile":
		var tools []string
		switch value {
		case "default":
			tools = protocol.DefaultTools
		case "minimal":
			tools = protocol.MinimalToolChoices
		default:
			return errors.New("tools profile must be default or minimal")
		}
		config.Tools = slices.Clone(tools)
		parsed.overrides.Tools = ptr(slices.Clone(tools))
	case "--max-subagents", "--max-agents":
		config.MaxSubagents = number("--max-subagents", 64)
	case "--sandbox-scan-limit":
		limit, err := strconv.ParseUint(value, 10, 64)
		if err != nil {
			return errors.New("sandbox scan limit must be a positive integer")
		}
		config.SandboxScanLimit = limit
	case "--state-dir":
		config.StateDir = value
	case "--shell-env":
		return shellEnvironmentEntry(parsed.environment, value)
	case "--shell-home":
		switch {
		case !strings.HasPrefix(value, "/"):
			return errors.New("--shell-home must be an absolute path")
		case len(value) > harness.MaxShellHomeLength:
			return fmt.Errorf("--shell-home must be at most %d bytes", harness.MaxShellHomeLength)
		case strings.ContainsRune(value, 0):
			return errors.New("--shell-home must not contain NUL")
		}
		config.ShellHome = text
	case "--read-only":
		config.ReadOnlyRoots = append(config.ReadOnlyRoots, value)
	case "--script":
		config.Script = text
	default:
		return fmt.Errorf("unknown option %s", flag)
	}
	return failure
}

func shellEnvironmentEntry(entries map[string]string, raw string) error {
	key, value, found := strings.Cut(raw, "=")
	if !found {
		return errors.New("--shell-env must be KEY=VALUE")
	}
	valid := key != ""
	for index, r := range key {
		letter := r == '_' || r < unicode.MaxASCII && unicode.IsLetter(r)
		valid = valid && (letter || index > 0 && r >= '0' && r <= '9')
	}
	if !valid {
		return errors.New("--shell-env key must be non-empty ASCII [A-Za-z_][A-Za-z0-9_]*")
	}
	upper := strings.ToUpper(key)
	for _, marker := range []string{"API_KEY", "TOKEN", "SECRET", "PASSWORD"} {
		if strings.Contains(upper, marker) {
			return fmt.Errorf("--shell-env key %s looks like a credential; shell environment never accepts credentials", key)
		}
	}
	if _, repeated := entries[key]; repeated {
		return fmt.Errorf("--shell-env key %s was specified more than once", key)
	}
	if len(entries) >= harness.MaxShellEnvironmentEntries {
		return fmt.Errorf("--shell-env accepts at most %d entries", harness.MaxShellEnvironmentEntries)
	}
	entries[key] = value
	return nil
}

// applyShellEnvironment merges flag values over the trusted configuration.
func applyShellEnvironment(config *harness.Config, entries map[string]string) error {
	added := 0
	for key := range entries {
		if !slices.Contains(sandbox.AllowedShellEnvironment, key) {
			return fmt.Errorf("--shell-env key %s is not allowed; only explicit build and toolchain variables are accepted", key)
		}
		if _, known := config.ShellEnvironment[key]; !known {
			added++
		}
	}
	if len(config.ShellEnvironment)+added > harness.MaxShellEnvironmentEntries {
		return fmt.Errorf("shell environment must have at most %d entries", harness.MaxShellEnvironmentEntries)
	}
	if config.ShellEnvironment == nil {
		config.ShellEnvironment = map[string]string{}
	}
	for key, value := range entries {
		config.ShellEnvironment[key] = value
	}
	if err := sandbox.ValidateShellEnvironment(config.ShellEnvironment); err != nil {
		return fmt.Errorf("invalid shell environment: %w", err)
	}
	return nil
}

func compatibleProvider(kind models.Kind) bool {
	_, named := kind.Endpoint()
	return named || kind == models.Compatible
}
