// Host configuration loaded only from an explicitly selected file.
package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// errNoModel is NoModelSelected in the form of an error string.
var errNoModel = errors.New("no model is selected; connect a provider with /login, then select a model with /model")

// Configuration constants.
const (
	InvalidConfiguration       = "invalid configuration or unknown fields"
	NoModelSelected            = "No model is selected. Connect a provider with /login, then select a model with /model."
	BareSlashPrompt            = "A bare / is a command prefix, not a message. Add a command name after it, or remove the slash."
	DefaultCompactReserve      = 16_384
	DefaultThresholdPercent    = 80
	DefaultKeepRecentTokens    = 20_000
	DefaultSummaryTokens       = 16_384
	MaxSummaryTokens           = 32_768
	DefaultPruneChars          = 4_096
	MaxCompactReserveTokens    = 1_000_000
	MaxCompactAfterTokens      = 1_000_000
	MinThresholdPercent        = 1
	MaxThresholdPercent        = 100
	MinPruneChars              = 256
	MaxPruneChars              = 16_384
	MaxShellEnvironmentEntries = 64
	MaxShellHomeLength         = 4_096
	MaxSubagentsLimit          = 8
)

var legacyDefaultTools = []string{"read", "write", "edit", "bash", "discover_tools", "web_search", "ask_user_question"}

var minimalTools = []string{"read", "search"}
var reviewTools = []string{"read", "write", "edit", "bash", "search"}

var hostInspectionProtectedPaths = []string{
	".ssh/**", ".aws/**", ".azure/**", ".kube/**", ".gnupg/**", ".netrc", ".npmrc",
	".pypirc", ".git-credentials", ".bash_history", ".zsh_history", ".python_history",
	".docker/config.json", ".config/gh/**", ".config/gcloud/**", ".mozilla/**",
	".config/google-chrome/**", ".config/chromium/**", ".config/BraveSoftware/**",
	".local/share/keyrings/**", ".env", ".env.*", "**/.env", "**/.env.*",
	"**/credentials.toml",
}

var credentialPaths = map[string][]string{
	"aws":        {"~/.aws/credentials", "~/.aws/config"},
	"gcloud":     {"~/.config/gcloud/application_default_credentials.json", "~/.config/gcloud/credentials.db"},
	"kubernetes": {"~/.kube/config"},
}

// ContextPruneConfig bounds model-free tool-result pruning.
type ContextPruneConfig struct {
	protocol.Closed
	Enabled  bool   `json:"enabled" wire:"default"`
	MaxChars uint64 `json:"max_chars" wire:"default"`
}

// DefaultContextPruneConfig is the default pruning configuration.
func DefaultContextPruneConfig() ContextPruneConfig {
	return ContextPruneConfig{Enabled: true, MaxChars: DefaultPruneChars}
}

// Profile is a named permission preset. It never selects a backend.
type Profile string

// Profiles.
const (
	ProfileDefault   Profile = "default"
	ProfileMinimal   Profile = "minimal"
	ProfileReview    Profile = "review"
	ProfileBenchmark Profile = "benchmark"
	ProfileYolo      Profile = "yolo"
)

// ProfileInvalid is the parse error.
const ProfileInvalid = "profile must be default, minimal, review, benchmark, or yolo"

// ParseProfile reads a profile.
func ParseProfile(value string) (Profile, error) {
	switch Profile(value) {
	case ProfileDefault, ProfileMinimal, ProfileReview, ProfileBenchmark, ProfileYolo:
		return Profile(value), nil
	}
	return "", errors.New(ProfileInvalid)
}

// UnmarshalJSON reads a profile and maps errors to the fixed configuration error.
func (p *Profile) UnmarshalJSON(data []byte) error {
	var text string
	if json.Unmarshal(data, &text) != nil {
		return errors.New(InvalidConfiguration)
	}
	profile, err := ParseProfile(text)
	if err != nil {
		return errors.New(InvalidConfiguration)
	}
	*p = profile
	return nil
}

// Mode is the tool mode of a profile.
func (p Profile) Mode() (policy.Mode, bool) {
	switch p {
	case ProfileDefault:
		return "", false
	case ProfileMinimal:
		return policy.ModePlan, true
	default:
		return policy.ModeExec, true
	}
}

// Tools is the profile tool set.
func (p Profile) Tools() ([]string, bool) {
	switch p {
	case ProfileDefault, ProfileYolo:
		return nil, false
	case ProfileMinimal, ProfileBenchmark:
		return append([]string(nil), minimalTools...), true
	case ProfileReview:
		return append([]string(nil), reviewTools...), true
	}
	return nil, false
}

// ToolApprovals is the profile approval switch.
func (p Profile) ToolApprovals() (bool, bool) {
	switch p {
	case ProfileDefault:
		return false, false
	case ProfileReview:
		return true, true
	default:
		return false, true
	}
}

// DelegationEnabled is the profile delegation switch.
func (p Profile) DelegationEnabled() (bool, bool) {
	switch p {
	case ProfileDefault:
		return false, false
	case ProfileYolo:
		return true, true
	default:
		return false, true
	}
}

// WebNetwork is the profile web-network switch.
func (p Profile) WebNetwork() (bool, bool) {
	switch p {
	case ProfileDefault, ProfileYolo:
		return false, false
	default:
		return false, true
	}
}

// Overrides are explicit launch values that beat a profile.
type Overrides struct {
	Mode              *policy.Mode
	Tools             *[]string
	ToolApprovals     *bool
	DelegationEnabled *bool
	WebNetwork        *bool
	Backend           *string
}

// Apply puts launch values onto the configuration.
func (o Overrides) Apply(config *Config) {
	if o.Mode != nil {
		config.Mode = *o.Mode
	}
	if o.Tools != nil {
		config.Tools = append([]string(nil), (*o.Tools)...)
	}
	if o.ToolApprovals != nil {
		config.ToolApprovals = *o.ToolApprovals
	}
	if o.DelegationEnabled != nil {
		config.DelegationEnabled = *o.DelegationEnabled
	}
	if o.WebNetwork != nil {
		config.WebNetwork = *o.WebNetwork
	}
	if o.Backend != nil {
		config.Backend = *o.Backend
	}
}

func overridesFromJSON(raw map[string]jsontext.Value) Overrides {
	var out Overrides
	field := func(name string) jsontext.Value {
		value, ok := raw[name]
		if !ok {
			return nil
		}
		return value
	}
	if value := field("mode"); value != nil && value.Kind() == '"' {
		var text string
		if json.Unmarshal(value, &text) == nil {
			if mode, ok := policy.ParseMode(text); ok {
				out.Mode = &mode
			}
		}
	}
	if value := field("tools"); value != nil && value.Kind() == '[' {
		var tools []string
		if json.Unmarshal(value, &tools) == nil && tools != nil {
			out.Tools = &tools
		}
	}
	for _, item := range []struct {
		name string
		out  **bool
	}{
		{"tool_approvals", &out.ToolApprovals},
		{"delegation_enabled", &out.DelegationEnabled},
		{"web_network", &out.WebNetwork},
	} {
		value := field(item.name)
		if value == nil || value.Kind() != 't' && value.Kind() != 'f' {
			continue
		}
		var flag bool
		if json.Unmarshal(value, &flag) == nil {
			copied := flag
			*item.out = &copied
		}
	}
	if value := field("backend"); value != nil && value.Kind() == '"' {
		var text string
		if json.Unmarshal(value, &text) == nil {
			copied := text
			out.Backend = &copied
		}
	}
	return out
}

// Apply puts a profile onto the configuration unless an override selected a value.
func (p Profile) Apply(config *Config, overrides Overrides) {
	config.Profile = func() *Profile { value := p; return &value }()
	if overrides.Mode == nil {
		if mode, ok := p.Mode(); ok {
			config.Mode = mode
		}
	}
	if overrides.Tools == nil {
		if tools, ok := p.Tools(); ok {
			config.Tools = tools
		}
	}
	if overrides.ToolApprovals == nil {
		if approvals, ok := p.ToolApprovals(); ok {
			config.ToolApprovals = approvals
		}
	}
	if overrides.DelegationEnabled == nil {
		if delegation, ok := p.DelegationEnabled(); ok {
			config.DelegationEnabled = delegation
		}
	}
	if overrides.WebNetwork == nil {
		if network, ok := p.WebNetwork(); ok {
			config.WebNetwork = network
		}
	}
}

// PermissionsConfig holds the deterministic guard overrides.
type PermissionsConfig struct {
	protocol.Closed
	OutsideRead    policy.GuardAction `json:"outside_read" wire:"default"`
	OutsideWrite   policy.GuardAction `json:"outside_write" wire:"default"`
	OutsideShell   policy.GuardAction `json:"outside_shell" wire:"default"`
	BashDefault    policy.GuardAction `json:"bash_default" wire:"default"`
	BashAllow      []string           `json:"bash_allow" wire:"default"`
	BashDeny       []string           `json:"bash_deny" wire:"default"`
	ProtectedRead  policy.GuardAction `json:"protected_read" wire:"default"`
	ProtectedWrite policy.GuardAction `json:"protected_write" wire:"default"`
	ProtectedPaths []string           `json:"protected_paths" wire:"default"`
}

// DefaultPermissionsConfig copies the built-in guard policy.
func DefaultPermissionsConfig() PermissionsConfig {
	guard := policy.DefaultGuardPolicy()
	return PermissionsConfig{
		OutsideRead: guard.OutsideRead, OutsideWrite: guard.OutsideWrite,
		OutsideShell: guard.OutsideShell, BashDefault: guard.BashDefault,
		BashAllow: append([]string{}, guard.BashAllow...), BashDeny: append([]string{}, guard.BashDeny...),
		ProtectedRead: guard.ProtectedRead, ProtectedWrite: guard.ProtectedWrite,
		ProtectedPaths: append([]string{}, guard.ProtectedPaths...),
	}
}

func (p PermissionsConfig) applyTo(guard *policy.GuardPolicy) {
	guard.OutsideRead = p.OutsideRead
	guard.OutsideWrite = p.OutsideWrite
	guard.OutsideShell = p.OutsideShell
	guard.BashDefault = p.BashDefault
	guard.BashAllow = append([]string{}, p.BashAllow...)
	guard.BashDeny = append([]string{}, p.BashDeny...)
	guard.ProtectedRead = p.ProtectedRead
	guard.ProtectedWrite = p.ProtectedWrite
	guard.ProtectedPaths = append([]string{}, p.ProtectedPaths...)
}

// ResourceKind is a resource catalog kind.
type ResourceKind string

// Resource kinds.
const (
	ResourceSkill     ResourceKind = "skill"
	ResourcePrompt    ResourceKind = "prompt"
	ResourceReference ResourceKind = "resource"
	ResourceSkillRoot ResourceKind = "skill_root"
)

// ResourceEntry is one configured resource catalog entry.
type ResourceEntry struct {
	protocol.Closed
	Name        string       `json:"name"`
	Kind        ResourceKind `json:"kind"`
	Description string       `json:"description"`
	Path        string       `json:"path"`
}

// SkillPreference is the user preference of one skill.
type SkillPreference struct {
	protocol.Closed
	Enabled      bool `json:"enabled" wire:"default"`
	AgentVisible bool `json:"agent_visible" wire:"default"`
	UserVisible  bool `json:"user_visible" wire:"default"`
}

// DefaultSkillPreference is enabled, agent hidden, user visible.
func DefaultSkillPreference() SkillPreference {
	return SkillPreference{Enabled: true, AgentVisible: false, UserVisible: true}
}

// UnmarshalJSON fills absent members from the default preference.
func (p *SkillPreference) UnmarshalJSON(data []byte) error {
	type plain SkillPreference
	value := plain(DefaultSkillPreference())
	if err := protocol.Decode(data, &value); err != nil {
		return err
	}
	*p = SkillPreference(value)
	return nil
}

// DiagnosticServer maps one extension to an LSP server.
type DiagnosticServer struct {
	protocol.Closed
	Configuration string `json:"configuration"`
	Server        string `json:"server"`
	Language      string `json:"language"`
}

// BackgroundCheck is one configured check.
type BackgroundCheck struct {
	protocol.Closed
	Configuration string   `json:"configuration"`
	Command       string   `json:"command"`
	Inputs        []string `json:"inputs"`
	TimeoutMS     uint64   `json:"timeout_ms"`
}

// Config is the host configuration.
type Config struct {
	protocol.Closed
	APIProxy              protocol.ProxyConfig          `json:"api_proxy" wire:"default"`
	Workspace             string                        `json:"workspace" wire:"default"`
	Backend               string                        `json:"backend" wire:"default"`
	AgentBackend          agent.Composition             `json:"agent_backend" wire:"default"`
	ContainerImage        *string                       `json:"container_image"`
	Quota                 sandbox.QuotaRequest          `json:"quota" wire:"default"`
	SandboxScanLimit      uint64                        `json:"sandbox_scan_limit" wire:"default"`
	Mode                  policy.Mode                   `json:"mode" wire:"default"`
	PermissionMode        *policy.PermissionMode        `json:"permission_mode"`
	ApprovalPolicy        *policy.ApprovalMode          `json:"-"`
	Permissions           PermissionsConfig             `json:"permissions" wire:"default"`
	Profile               *Profile                      `json:"profile"`
	Provider              *models.Kind                  `json:"provider"`
	PinnedModel           *RoleRoute                    `json:"pinned_model"`
	DefaultModels         *DefaultModels                `json:"default_models"`
	DefaultModelOverride  bool                          `json:"-"`
	LaunchDefaultModels   *DefaultModels                `json:"-"`
	Fallback              *RoleRoute                    `json:"fallback"`
	ADHD                  bool                          `json:"adhd" wire:"default"`
	ProviderRetries       uint64                        `json:"provider_retries" wire:"default"`
	ProviderRotation      bool                          `json:"provider_rotation" wire:"default"`
	AutoContinueOnQuota   bool                          `json:"auto_continue_on_quota" wire:"default"`
	AutomaticJobResponse  bool                          `json:"automatic_job_response" wire:"default"`
	JobBudgetMS           *uint64                       `json:"job_budget_ms"`
	ReasoningEffort       *models.ReasoningEffort       `json:"reasoning_effort"`
	ReasoningTrace        bool                          `json:"reasoning_trace" wire:"default"`
	CompactReserveTokens  uint64                        `json:"compact_reserve_tokens" wire:"default"`
	CompactThresholdPct   uint64                        `json:"compact_threshold_percent" wire:"default"`
	CompactAfterTokens    uint64                        `json:"compact_after_tokens" wire:"default"`
	CompactKeepRecent     uint64                        `json:"compact_keep_recent_tokens" wire:"default"`
	CompactSummaryTokens  uint64                        `json:"compact_summary_tokens" wire:"default"`
	CompactParallelPrep   bool                          `json:"compact_parallel_prepare" wire:"default"`
	CompactBackground     bool                          `json:"compact_background" wire:"default"`
	ContextPrune          ContextPruneConfig            `json:"context_prune" wire:"default"`
	StaleToolChars        *uint64                       `json:"stale_tool_chars"`
	InstructionFiles      []string                      `json:"instruction_files" wire:"default"`
	DeferredTools         []string                      `json:"deferred_tools" wire:"default"`
	DeferOptionalTools    bool                          `json:"defer_optional_tools" wire:"default"`
	WebNetwork            bool                          `json:"web_network" wire:"default"`
	BrowserDownloads      bool                          `json:"browser_downloads" wire:"default"`
	SandboxNetwork        bool                          `json:"sandbox_network" wire:"default"`
	SandboxSSHAgent       bool                          `json:"sandbox_ssh_agent" wire:"default"`
	SandboxReadOnlyHome   bool                          `json:"sandbox_read_only_home" wire:"default"`
	SandboxCPUCores       uint16                        `json:"sandbox_cpu_cores" wire:"default"`
	SandboxCPUMap         sandbox.CPUMap                `json:"sandbox_cpu_map" wire:"default"`
	SandboxCPUList        string                        `json:"sandbox_cpu_list" wire:"default"`
	SandboxMemoryMB       uint64                        `json:"sandbox_memory_mb" wire:"default"`
	SandboxScratchMB      uint64                        `json:"sandbox_scratch_mb" wire:"default"`
	CredentialsAWS        bool                          `json:"credentials_aws" wire:"default"`
	CredentialsGCloud     bool                          `json:"credentials_gcloud" wire:"default"`
	CredentialsKubernetes bool                          `json:"credentials_kubernetes" wire:"default"`
	ToolApprovals         bool                          `json:"tool_approvals" wire:"default"`
	Yolo                  bool                          `json:"yolo" wire:"default"`
	Resources             []ResourceEntry               `json:"resources" wire:"default"`
	ResourceLoading       *bool                         `json:"resource_loading_enabled" wire:"default"`
	Skills                map[string]SkillPreference    `json:"skills" wire:"default"`
	Extensions            protocol.ExtensionPreferences `json:"extensions" wire:"default"`
	Model                 *string                       `json:"model"`
	Endpoints             map[string]string             `json:"endpoints,omitempty" wire:"default"`
	RoleSources           map[string]string             `json:"role_sources,omitempty" wire:"default"`
	Roles                 map[string]RoleRoute          `json:"roles" wire:"default"`
	Prewalk               Prewalk                       `json:"prewalk" wire:"default"`
	PrewalkInto           Role                          `json:"prewalk_into" wire:"default"`
	Advisor               Advisor                       `json:"advisor" wire:"default"`
	Endpoint              *string                       `json:"endpoint"`
	ReadOnlyRoots         []string                      `json:"read_only_roots" wire:"default"`
	WritableRoots         []string                      `json:"writable_roots" wire:"default"`
	StateDir              string                        `json:"state_dir" wire:"default"`
	SessionRetentionDays  uint64                        `json:"session_retention_days" wire:"default"`
	ArchivedToolLimitKB   uint64                        `json:"archived_tool_limit_kb" wire:"default"`
	Git                   GitIdentity                   `json:"git" wire:"default"`
	ShellEnvironment      map[string]string             `json:"shell_environment" wire:"default"`
	SharedEnvironment     map[string]string             `json:"-"`
	CleanEnvironment      bool                          `json:"clean_environment" wire:"default"`
	ShellHome             *string                       `json:"shell_home"`
	Tools                 []string                      `json:"tools" wire:"default"`
	DelegationEnabled     bool                          `json:"delegation_enabled" wire:"default"`
	MaxSubagents          uint64                        `json:"max_subagents" wire:"default"`
	Modules               []string                      `json:"modules" wire:"default"`
	ProjectTrust          []trust.Approval              `json:"project_trust" wire:"default"`
	PostEditDiagnostics   map[string]DiagnosticServer   `json:"post_edit_diagnostics" wire:"default"`
	BackgroundChecks      map[string]BackgroundCheck    `json:"background_checks" wire:"default"`
	Script                *string                       `json:"script"`
	AutoResume            bool                          `json:"auto_resume" wire:"default"`
	InteractiveResume     *bool                         `json:"interactive_resume,omitzero"`
	ReadOnlyHost          bool                          `json:"-"`
	ReadOnlyReason        *string                       `json:"-"`
	// Runtime prompt composition follows the live guard, not stale launch flags.
	promptGuard *policy.Guard
}

// DefaultConfig returns a fresh configuration with every default.
func DefaultConfig() Config {
	workspace, err := os.Getwd()
	if err != nil {
		workspace = "."
	}
	return Config{
		APIProxy:             protocol.DefaultProxyConfig(),
		Workspace:            workspace,
		Backend:              "bubblewrap",
		AgentBackend:         agent.Composition{},
		Quota:                sandbox.QuotaRequest{},
		SandboxScanLimit:     sandbox.MaxScanLimit,
		Mode:                 policy.ModeExec,
		Permissions:          DefaultPermissionsConfig(),
		ProviderRetries:      2,
		ProviderRotation:     true,
		AutoContinueOnQuota:  true,
		ReasoningTrace:       true,
		CompactReserveTokens: DefaultCompactReserve,
		CompactThresholdPct:  DefaultThresholdPercent,
		CompactAfterTokens:   protocol.DefaultCompactAfterTokens,
		CompactKeepRecent:    DefaultKeepRecentTokens,
		CompactSummaryTokens: DefaultSummaryTokens,
		ContextPrune:         DefaultContextPruneConfig(),
		InstructionFiles:     []string{},
		DeferredTools:        []string{},
		DeferOptionalTools:   true,
		WebNetwork:           true,
		SandboxNetwork:       true,
		SandboxScratchMB:     protocol.DefaultSandboxScratchMB,
		SandboxCPUMap:        sandbox.CPUFirst,
		Resources:            []ResourceEntry{},
		Skills:               map[string]SkillPreference{},
		Extensions:           protocol.DefaultExtensionPreferences(),
		Endpoints:            map[string]string{},
		RoleSources:          map[string]string{},
		Roles:                map[string]RoleRoute{},
		Prewalk:              PrewalkOff,
		PrewalkInto:          RoleSmol,
		Advisor:              defaultAdvisor(),
		ReadOnlyRoots:        []string{},
		WritableRoots:        []string{},
		StateDir:             DefaultDir(),
		SessionRetentionDays: protocol.DefaultSessionRetentionDays,
		ArchivedToolLimitKB:  protocol.DefaultArchivedToolLimitKB,
		ShellEnvironment:     map[string]string{},
		SharedEnvironment:    map[string]string{},
		CleanEnvironment:     false,
		Tools:                append([]string{}, protocol.DefaultTools...),
		MaxSubagents:         2,
		Modules:              []string{},
		ProjectTrust:         []trust.Approval{},
		PostEditDiagnostics:  map[string]DiagnosticServer{},
		BackgroundChecks:     map[string]BackgroundCheck{},
	}
}

// MarshalJSON writes the persisted configuration without retired members.
func (c Config) MarshalJSON() ([]byte, error) {
	type plain Config
	data, err := json.Marshal(plain(c), json.Deterministic(true))
	if err != nil {
		return nil, err
	}
	var members map[string]jsontext.Value
	if err := json.Unmarshal(data, &members); err != nil {
		return nil, err
	}
	delete(members, "automatic_job_response")
	delete(members, "compact_parallel_prepare")
	delete(members, "compact_background")
	return json.Marshal(members, json.Deterministic(true))
}

func deserializationError(err error) string {
	message := err.Error()
	if strings.Contains(message, InvalidRoleRoute) {
		return InvalidRoleRoute
	}
	if strings.Contains(message, InvalidRoleModel) {
		return InvalidRoleModel
	}
	return InvalidConfiguration
}

type rustError struct {
	message string
	cause   error
}

func (e *rustError) Error() string { return e.message }
func (e *rustError) Unwrap() error { return e.cause }

func rustIOError(err error) error {
	if err == nil {
		return nil
	}
	var errno syscall.Errno
	if errors.As(err, &errno) {
		text := errno.Error()
		if text != "" {
			text = strings.ToUpper(text[:1]) + text[1:]
		}
		return &rustError{fmt.Sprintf("%s (os error %d)", text, uintptr(errno)), errno}
	}
	if errors.Is(err, os.ErrNotExist) {
		return &rustError{"No such file or directory (os error 2)", syscall.ENOENT}
	}
	if errors.Is(err, os.ErrPermission) {
		return &rustError{"Permission denied (os error 13)", syscall.EACCES}
	}
	return err
}

// LoadConfig reads and validates one explicitly selected file.
func LoadConfig(path string) (Config, error) {
	var empty Config
	data, err := os.ReadFile(path)
	if err != nil {
		return empty, fmt.Errorf("cannot read selected configuration: %w", rustIOError(err))
	}
	if len(data) > 65536 {
		return empty, errors.New("configuration exceeds 64 KiB")
	}
	extension := strings.ToLower(strings.TrimPrefix(filepath.Ext(path), "."))
	var jsonData []byte
	switch extension {
	case "yml", "yaml":
		jsonData, err = yamlToJSON(data)
		if err != nil {
			return empty, errors.New(InvalidConfiguration)
		}
	case "json":
		jsonData = data
	default:
		if converted, yamlErr := yamlToJSON(data); yamlErr == nil {
			jsonData = converted
		} else {
			jsonData = data
		}
	}
	var rawValue jsontext.Value = jsonData
	if !rawValue.IsValid() {
		if extension == "yml" || extension == "yaml" {
			return empty, errors.New(InvalidConfiguration)
		}
		return empty, errors.New(InvalidConfiguration)
	}
	var rawMembers map[string]jsontext.Value
	if json.Unmarshal(jsonData, &rawMembers) != nil {
		return empty, errors.New(InvalidConfiguration)
	}
	if rawMembers == nil {
		return empty, errors.New(InvalidConfiguration)
	}
	if legacy, ok := rawMembers["max_agents"]; ok {
		if _, both := rawMembers["max_subagents"]; both {
			return empty, errors.New(InvalidConfiguration)
		}
		delete(rawMembers, "max_agents")
		rawMembers["max_subagents"] = legacy
		jsonData, err = json.Marshal(rawMembers, json.Deterministic(true))
		if err != nil {
			return empty, errors.New(InvalidConfiguration)
		}
	}
	config := DefaultConfig()
	if err := protocol.Decode(jsonData, &config); err != nil {
		return empty, errors.New(deserializationError(err))
	}
	if config.Profile != nil {
		config.Profile.Apply(&config, overridesFromJSON(rawMembers))
	} else {
		config.migrateLegacyDefaultTools()
	}
	config.migrateDiscoveryTools()
	config.dropRemovedTools()
	config.ResolveReasoning()
	if err := config.Validate(); err != nil {
		return empty, err
	}
	return config, nil
}

// migrateDiscoveryTools merges legacy names without enabling resource access
// that the old tool list omitted. The saved flag survives later menu edits.
func (c *Config) migrateDiscoveryTools() {
	legacy := containsString(c.Tools, "discover_tools") || containsString(c.Tools, "resources")
	if legacy {
		for index, name := range c.Tools {
			if containsString(c.Tools[:index], name) {
				return // Keep duplicates for normal configuration validation.
			}
		}
		if c.ResourceLoading == nil {
			enabled := containsString(c.Tools, "resources")
			c.ResourceLoading = &enabled
		}
		names := []string{}
		for _, name := range c.Tools {
			if name == "discover_tools" || name == "resources" {
				name = "discover_resources"
			}
			if !containsString(names, name) {
				names = append(names, name)
			}
		}
		c.Tools = names
	}
	c.DeferredTools = slices.DeleteFunc(c.DeferredTools, func(name string) bool {
		return name == "resources"
	})
}

// modelResourcesEnabled preserves legacy content-loading choices. Manual skill
// activation uses its own host path and does not depend on this flag.
func (c *Config) modelResourcesEnabled() bool {
	if c.ResourceLoading != nil {
		return *c.ResourceLoading
	}
	return containsString(c.Tools, "discover_resources") || containsString(c.Tools, "resources")
}

// dropRemovedTools ignores the names of removed tools and modules, so that
// saved settings which name them still load.
func (c *Config) dropRemovedTools() {
	removed := func(name string) bool {
		return name == "browser" || name == "runtime_contract" || name == "url_context"
	}
	c.Tools = slices.DeleteFunc(c.Tools, removed)
	c.DeferredTools = slices.DeleteFunc(c.DeferredTools, removed)
	c.Modules = slices.DeleteFunc(c.Modules, removed)
}

func (c *Config) migrateLegacyDefaultTools() {
	legacy := append([]string{}, legacyDefaultTools...)
	withJobs := append([]string{}, legacy...)
	withJobs = append(withJobs[:4], append([]string{"jobs"}, withJobs[4:]...)...)
	var previous []string
	for _, name := range protocol.DefaultTools {
		if name != "search" {
			previous = append(previous, name)
		}
	}
	equal := func(other []string) bool {
		if len(c.Tools) != len(other) {
			return false
		}
		for i := range other {
			if c.Tools[i] != other[i] {
				return false
			}
		}
		return true
	}
	previousLegacy := []string{"read", "write", "edit", "bash", "jobs", "service", "discover_tools", "web_search", "ask_user_question", "resources"}
	if equal(legacy) || equal(withJobs) || equal(previous) || equal(previousLegacy) {
		if equal(legacy) {
			c.Tools = append(c.Tools[:4], append([]string{"jobs"}, c.Tools[4:]...)...)
		}
		c.Tools = append(c.Tools[:1], append([]string{"search"}, c.Tools[1:]...)...)
	}
}

// SaveYAML atomically writes the configuration with owner-only permissions.
func (c Config) SaveYAML(path string) error {
	directory := filepath.Dir(path)
	if !strings.ContainsRune(path, os.PathSeparator) || directory == "" {
		return errors.New("configuration needs a parent directory")
	}
	data, err := protocol.Encode(c)
	if err != nil {
		return errors.New("configuration serialization failed")
	}
	yamlData, err := jsonToYAML(data)
	if err != nil {
		return errors.New("configuration serialization failed")
	}
	if len(yamlData) > 65536 {
		return errors.New("configuration exceeds 64 KiB")
	}
	temporary, err := os.CreateTemp(directory, ".tmp*")
	if err != nil {
		return rustIOError(err)
	}
	name := temporary.Name()
	defer cleanup.Remove(name)
	if err := temporary.Chmod(0o600); err != nil {
		cleanup.Close(temporary)
		return rustIOError(err)
	}
	if _, err := temporary.Write(yamlData); err != nil {
		cleanup.Close(temporary)
		return rustIOError(err)
	}
	if err := temporary.Sync(); err != nil {
		cleanup.Close(temporary)
		return rustIOError(err)
	}
	if err := temporary.Close(); err != nil {
		return rustIOError(err)
	}
	if err := os.Rename(name, path); err != nil {
		return rustIOError(err)
	}
	parent, err := os.Open(directory)
	if err != nil {
		return rustIOError(err)
	}
	defer cleanup.Close(parent)
	if err := parent.Sync(); err != nil {
		return rustIOError(err)
	}
	return nil
}

// SessionsDir is the canonical journal directory.
func (c *Config) SessionsDir() string { return SessionsDir(c.StateDir) }

// DownloadDir is the safe download folder.
func (c *Config) DownloadDir() string { return DownloadDir(c.Workspace, c.StateDir) }

// ProjectCommand delegates to the project trust gate.
func (c *Config) ProjectCommand(configuration, family, name string) (trust.ApprovedCommand, error) {
	return trust.Command(c.Workspace, configuration, c.ProjectTrust, family, name)
}

// SelectedProvider is the configured provider, when one is selected.
func (c *Config) SelectedProvider() *models.Kind { return c.Provider }

// HasSelection reports a provider selection.
func (c *Config) HasSelection() bool { return c.Provider != nil }

// ModelID is the selected or default model identity.
func (c *Config) ModelID() string {
	if c.Model != nil {
		return *c.Model
	}
	if c.Provider == nil {
		return "gpt-6.1-sol"
	}
	switch *c.Provider {
	case models.OpenAI:
		return "gpt-4.1"
	case models.Anthropic, models.Claude:
		return "claude-sonnet-4-6"
	case models.OpenCode, models.OpenCodeGo:
		return "kimi-k3"
	case models.CommandCode, models.CommandCodeSub:
		return "gpt-6-sol"
	case models.Codex:
		return "gpt-6.1-sol"
	}
	if _, compatible := c.Provider.Endpoint(); compatible {
		return ""
	}
	return "gpt-6.1-sol"
}

// EndpointFor is the URL of a compatible endpoint.
func (c *Config) EndpointFor(kind models.Kind) *string {
	name, compatible := kind.Endpoint()
	if !compatible {
		return nil
	}
	if url, ok := c.Endpoints[name]; ok {
		return &url
	}
	if kind == models.Compatible && c.Provider != nil && *c.Provider == kind {
		return c.Endpoint
	}
	return nil
}

// NormalizeEndpoint makes endpoint match the selected compatible route.
func (c *Config) NormalizeEndpoint() {
	if c.Provider == nil {
		return
	}
	kind := *c.Provider
	if _, compatible := kind.Endpoint(); !compatible {
		return
	}
	url := c.EndpointFor(kind)
	if kind == models.Compatible && url != nil {
		if _, exists := c.Endpoints["local"]; !exists {
			c.Endpoints["local"] = *url
		}
	}
	if url == nil {
		c.Endpoint = nil
	} else {
		copied := *url
		c.Endpoint = &copied
	}
}

// ResolveReasoning replaces stored reasoning preferences the active model cannot honor.
func (c *Config) ResolveReasoning() {
	c.NormalizeEndpoint()
	endpoints := map[string]string{}
	for key, value := range c.Endpoints {
		endpoints[key] = value
	}
	var local *string
	if url, ok := endpoints["local"]; ok {
		copied := url
		local = &copied
	}
	stateDir := c.StateDir
	endpoint := c.Endpoint
	provider := c.Provider
	resolve := func(kind models.Kind, model string, effort *models.ReasoningEffort) *models.ReasoningEffort {
		var target *string
		if name, compatible := kind.Endpoint(); compatible {
			if url, ok := endpoints[name]; ok {
				copied := url
				target = &copied
			} else if kind == models.Compatible && local != nil {
				target = local
			}
		} else if provider != nil && *provider == kind {
			target = endpoint
		}
		return ResolveReasoningEffortForEndpoint(kind, stateDir, model, effort, target)
	}
	if c.DefaultModels != nil {
		for _, slot := range c.DefaultModels.RoutesMut() {
			slot.Route.Thinking = resolve(slot.Route.Provider, slot.Route.Model, slot.Route.Thinking)
		}
	}
	if c.LaunchDefaultModels != nil {
		for _, slot := range c.LaunchDefaultModels.RoutesMut() {
			slot.Route.Thinking = resolve(slot.Route.Provider, slot.Route.Model, slot.Route.Thinking)
		}
	}
	if c.PinnedModel != nil {
		c.ReasoningEffort = resolve(c.PinnedModel.Provider, c.PinnedModel.Model, c.ReasoningEffort)
	} else if c.Provider != nil {
		c.ReasoningEffort = resolve(*c.Provider, c.ModelID(), c.ReasoningEffort)
	}
}

// EffectiveDeferredTools lists schemas hidden until discovery.
func (c *Config) EffectiveDeferredTools() []string {
	if c.AgentBackend.Source("tools") == agent.SourceSlim {
		return []string{}
	}
	names := []string{}
	seen := map[string]bool{}
	push := func(name string) {
		if containsString(protocol.MinimalToolChoices, name) || name == "discover_resources" || name == "discover_tools" || name == "resources" ||
			name == "delegate" && !c.DelegationEnabled || strings.HasPrefix(name, "mcp__") || seen[name] {
			return
		}
		seen[name] = true
		names = append(names, name)
	}
	for _, name := range c.DeferredTools {
		push(name)
	}
	if c.DeferOptionalTools {
		for _, name := range c.Tools {
			push(name)
		}
		if c.DelegationEnabled {
			push("delegate")
		}
	}
	return names
}

// EffectiveTools lists the enabled tools with delegate and discovery rows.
func (c *Config) EffectiveTools() []string {
	if c.AgentBackend.Source("tools") == agent.SourceSlim {
		out := []string{}
		for _, name := range []string{"read", "bash", "edit", "write"} {
			if containsString(c.Tools, name) {
				out = append(out, name)
			}
		}
		return out
	}
	// Delegation is derived from the sub-agent setting, not a legacy tools entry.
	tools := make([]string, 0, len(c.Tools)+1)
	for _, name := range c.Tools {
		if name == "discover_tools" || name == "resources" {
			name = "discover_resources"
		}
		if name != "delegate" && !containsString(tools, name) {
			tools = append(tools, name)
		}
	}
	if c.DelegationEnabled {
		tools = append(tools, "delegate")
	}
	if len(c.EffectiveDeferredTools()) > 0 && !containsString(tools, "discover_resources") {
		tools = append(tools, "discover_resources")
	}
	return tools
}

func containsString(list []string, value string) bool {
	for _, item := range list {
		if item == value {
			return true
		}
	}
	return false
}
