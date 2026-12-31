package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strings"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// SettingsAuthorize accepts an update only from the trusted control channel.
func SettingsAuthorize(update protocol.SettingsUpdate, revision uint64, trusted bool) error {
	if !trusted {
		return errors.New("settings require the trusted client control channel")
	}
	if update.Revision != revision {
		return errors.New("settings changed; reload before applying")
	}
	return update.Validate()
}

var editableKeys = map[string]bool{
	"agent_backend": true, "provider": true, "pinned_model": true, "model": true,
	"backend": true, "container_image": true, "auto_resume": true, "reasoning_trace": true,
	"clean_environment": true, "mode": true, "permission_mode": true, "tools": true,
	"defer_optional_tools": true, "modules": true, "delegation_enabled": true,
	"max_subagents": true, "provider_rotation": true, "auto_continue_on_quota": true,
	"job_budget_ms": true, "fallback": true, "adhd": true, "compact_reserve_tokens": true,
	"compact_threshold_percent": true, "compact_after_tokens": true,
	"compact_keep_recent_tokens": true, "compact_summary_tokens": true,
	"sandbox_network": true, "sandbox_ssh_agent": true, "web_network": true,
	"browser_downloads":      true,
	"sandbox_read_only_home": true, "sandbox_cpu_map": true, "sandbox_cpu_cores": true,
	"sandbox_cpu_list": true, "sandbox_memory_mb": true, "sandbox_scratch_mb": true,
	"credentials_aws": true, "credentials_gcloud": true, "credentials_kubernetes": true,
	"read_only_roots": true, "writable_roots": true, "session_retention_days": true,
	"archived_tool_limit_kb": true, "git.name": true, "git.email": true, "quota": true,
}

func endpointOrigin(endpoint string) string {
	scheme, rest, found := strings.Cut(endpoint, "://")
	if !found {
		return "custom endpoint (redacted)"
	}
	authority := rest
	if index := strings.IndexAny(rest, "/?#"); index >= 0 {
		authority = rest[:index]
	}
	host := authority
	if at := strings.LastIndex(authority, "@"); at >= 0 {
		host = authority[at+1:]
	}
	return scheme + "://" + host
}

func jsonTextValue(value any) jsontext.Value {
	data, err := protocol.Encode(value)
	if err != nil {
		panic(err)
	}
	return jsontext.Value(data)
}

func jsonTextString(text string) jsontext.Value { return jsonTextValue(text) }
func jsonTextBool(value bool) jsontext.Value    { return jsontext.Value(fmt.Sprintf("%t", value)) }
func jsonTextNull() jsontext.Value              { return jsontext.Value("null") }

func jsonTextMembers(value any) map[string]jsontext.Value {
	data, err := protocol.Encode(value)
	if err != nil {
		panic(err)
	}
	var members map[string]jsontext.Value
	if err := json.Unmarshal(data, &members); err != nil {
		panic(err)
	}
	return members
}

func (c *Config) selectedProviderName() string {
	if c.SelectedProvider() == nil {
		return ""
	}
	return ProviderName(*c.SelectedProvider())
}

func settingsDisplayValue(config *Config, values map[string]jsontext.Value, key string) jsontext.Value {
	switch key {
	case "agent_backend":
		preset := config.AgentBackend.Preset
		if preset == "" {
			preset = "spore-regular"
		}
		return jsonTextString(string(preset))
	case "auto_resume":
		return jsonTextBool(config.InteractiveResume == nil || *config.InteractiveResume)
	case "pinned_model":
		if config.PinnedModel != nil {
			return jsonTextString(config.PinnedModel.Label())
		}
		return jsonTextString("auto")
	case "fallback":
		if config.Fallback == nil {
			return jsonTextNull()
		}
		return jsonTextString(ProviderName(config.Fallback.Provider) + "/" + config.Fallback.Model)
	case "project_trust":
		return jsonTextString(fmt.Sprintf("%d reviewed configuration(s)", len(config.ProjectTrust)))
	case "post_edit_diagnostics":
		return jsonTextString(fmt.Sprintf("%d file extension mapping(s)", len(config.PostEditDiagnostics)))
	case "background_checks":
		return jsonTextString(fmt.Sprintf("%d configured check(s)", len(config.BackgroundChecks)))
	case "modules":
		modules := shippedModuleNames()
		if len(modules) == 0 {
			return jsonTextString("none available")
		}
		return jsonTextString(fmt.Sprintf("%d available: %s", len(modules), strings.Join(modules, ", ")))
	case "provider":
		return jsonTextString(config.selectedProviderName())
	case "model":
		if config.Model == nil {
			return jsonTextString("")
		}
		return jsonTextString(*config.Model)
	case "endpoint":
		if config.Endpoint == nil {
			return jsonTextString("provider default")
		}
		return jsonTextString(endpointOrigin(*config.Endpoint))
	case "script":
		if config.Script != nil {
			return jsonTextString("configured (redacted)")
		}
		return jsonTextString("not configured")
	}
	if value, ok := values[key]; ok {
		return value.Clone()
	}
	return jsonTextNull()
}

func settingsApplicationText(key string) string {
	switch {
	case key == "state_dir":
		return "new trusted launch"
	case slices.Contains(protocol.RestartKeys(map[string]jsontext.Value{key: nil}), key):
		return "applied by an automatic restart"
	case slices.Contains(protocol.StorageKeys, key):
		return "next automatic cleanup or /storage clean"
	}
	return "immediate after Apply"
}

func settingsConfirmationText(key string) *string {
	var text string
	switch key {
	case "delegation_enabled":
		text = "Delegation can incur extra provider usage. Child results require review. This setting changes on the restart that Apply performs."
	case "backend":
		text = "This changes the default backend for sessions without a stored choice. To change only the current session, cancel and use /sandbox. The none backend has no filesystem or network isolation; Bubblewrap isolates both. This setting changes on the restart that Apply performs."
	case "sandbox_ssh_agent":
		text = "Enabling the sandbox SSH agent lets sandbox commands authenticate and sign with loaded keys. Private keys are not exposed, but this access is not GitHub-scoped: commands can use any loaded key wherever it is accepted. Enable only for commands you trust. This setting changes on the restart that Apply performs."
	case "sandbox_network":
		text = "Sandbox network shares the host network inside Bubblewrap isolation. It changes on the restart that Apply performs and is separate from web tool network access."
	case "web_network":
		text = "Web network lets web_search send search queries or fetch a public HTTPS URL directly. It changes on the restart that Apply performs and is separate from sandbox network access. Do not submit secrets."
	case "browser_downloads":
		text = "Browser downloads lets web pages save files into the download folder without a prompt. The files are untrusted. It changes on the restart that Apply performs."
	case "sandbox_cpu_map", "sandbox_cpu_cores", "sandbox_cpu_list":
		text = "This changes which CPUs the session may use. The limit covers the server and every command it starts, and changes on the restart that Apply performs."
	case "sandbox_scratch_mb":
		text = "The private scratch of one session may use at most this much disk space. Zero removes the limit. The host measures the size every two seconds while a command runs, so a fast writer can pass the limit by a large margin before the next check. This is a guard against a runaway command and not a hard ceiling. A command over the limit ends with a named error. This setting changes on the restart that Apply performs."
	case "sandbox_memory_mb":
		text = "A shell command may use at most this much memory. Zero removes the limit. The kernel stops a command over the bound, and a host without a delegated cgroup refuses the command. This setting changes on the restart that Apply performs."
	case "credentials_aws":
		text = "The agent can read the AWS access key and secret, and any sandboxed command can read them too. The value becomes part of the session journal. This setting changes on the restart that Apply performs."
	case "credentials_gcloud":
		text = "The agent can read the Google Cloud application default credentials, and any sandboxed command can read them too. The refresh token becomes part of the session journal. This setting changes on the restart that Apply performs."
	case "credentials_kubernetes":
		text = "The agent can read the Kubernetes client configuration, and any sandboxed command can read it too. The cluster credentials become part of the session journal. This setting changes on the restart that Apply performs."
	case "sandbox_read_only_home":
		text = "Make home visible shows the real host HOME inside the sandbox as read-only at its real path, and HOME and `~` name that path. The workspace stays writable at its host path and at /workspace, Spore state stays readable, and the account store plus known credentials are masked. Not available with the none backend."
	case "read_only_roots":
		text = "Read-only paths expose host files to sandboxed tools on the restart that Apply performs. Mount only directories that are safe to read; the paths remain read-only."
	case "writable_roots":
		text = "Writable project roots stay writable inside Bubblewrap at their host paths, so one session can work across projects. .git/hooks, .git/config, and .spore inside a root stay read-only, and denied paths stay masked. The none backend ignores the mount and keeps the guard rules."
	case "mode":
		text = "Tool mode changes immediately after Apply. EXEC permits configured write and execution tools; PLAN limits writes to .agent-work/. Existing policy checks remain active."
	case "permission_mode":
		text = "Permission mode changes the command approval posture on the restart that Apply performs. Strict is hard PLAN, guarded applies deterministic guard decisions with one-call approvals, permissive keeps current EXEC behavior, and yolo disables approvals. The sandbox backend does not change."
	case "tools":
		text = "Enabled tools change on the restart that Apply performs. Write, edit, and bash can change files or execute commands. The active sandbox and policy do not change now."
	case "defer_optional_tools":
		text = "Optional tool schemas stay hidden until discover_resources loads them. This setting changes on the restart that Apply performs; bare tools and discovery remain advertised."
	case "modules":
		text = "Modules add trusted compiled tools on the restart that Apply performs. A module's tools still need policy grants and can execute commands."
	default:
		return nil
	}
	return &text
}

func settingsCPUmapText() string {
	text := protocol.Description("sandbox_cpu_map")
	if allowed, err := sandbox.AllowedCPUs(); err == nil {
		text += fmt.Sprintf(" Allowed CPUs: %s.", sandbox.FormatCPUList(allowed))
		if shared := sandbox.CPUSiblings(allowed); shared != "" {
			text += fmt.Sprintf(" CPUs that share a core: %s.", shared)
		}
	}
	if state, ok := sandbox.SessionCPUState(); ok {
		strict := "not strict"
		if state.Strict {
			strict = "strict"
		}
		text += fmt.Sprintf(" This session: CPUs %s, %s.", sandbox.FormatCPUList(state.Applied), strict)
	}
	return text
}

func settingsEmptyChoices() []jsontext.Value { return []jsontext.Value{} }

func settingsChoiceStrings(values []string) []jsontext.Value {
	out := make([]jsontext.Value, len(values))
	for i, value := range values {
		out[i] = jsonTextString(value)
	}
	return out
}

func settingsPushComponents(config *Config, entries *[]protocol.Setting) {
	composition := &config.AgentBackend
	chosen := []*agent.Source{
		composition.SystemPrompt, composition.Instructions, composition.Tools,
		composition.ToolSchemas, composition.ToolOutput, composition.AgentLoop,
		composition.Context, composition.Transport,
	}
	var replaced []string
	for order, part := range agent.Parts {
		value := jsonTextString(string(composition.Source(part)))
		inheritsTools := part == "tool_schemas" && composition.Tools != nil
		source := "inherited from Agent backend"
		if chosen[order] != nil {
			source = "component override"
		} else if part == "tool_output" {
			source = "shared regular output default"
		} else if inheritsTools {
			source = "inherited from the tools source"
		}
		key := "agent_components." + part
		if chosen[order] != nil {
			replaced = append(replaced, fmt.Sprintf("%s (%s)", protocol.Title(key), string(composition.Source(part))))
		}
		restriction := fmt.Sprintf("Set through --%s-source or the configuration file", strings.ReplaceAll(part, "_", "-"))
		*entries = append(*entries, protocol.Setting{
			Key: key, Group: protocol.Group(key), Value: value, Saved: jsonTextNull(),
			Source: "active configuration", Scope: "user default", Application: "read-only",
			Restriction: &restriction, Choices: settingsEmptyChoices(),
			Confirmation: nil, Kind: "read-only",
			Description: fmt.Sprintf("Effective source of this component, %s.", source),
			Default:     jsonTextNull(), MaxLength: 0,
			Order: protocol.Order("agent_backend") + 1 + uint32(order),
		})
	}
	if len(replaced) > 0 {
		for i := range *entries {
			if (*entries)[i].Key == "agent_backend" {
				text := fmt.Sprintf("Saving Agent backend replaces these component overrides: %s.", strings.Join(replaced, ", "))
				(*entries)[i].Confirmation = &text
				break
			}
		}
	}
}

func settingsPushGuardLists(config *Config, entries *[]protocol.Setting) {
	rows := &config.Permissions
	items := []struct {
		list  string
		count int
	}{
		{"bash_allow", len(rows.BashAllow)},
		{"bash_deny", len(rows.BashDeny)},
		{"protected_paths", len(rows.ProtectedPaths)},
	}
	for order, item := range items {
		key := "permissions." + item.list
		var restriction *string
		if config.ReadOnlyHost {
			text := "Read-only host inspection forces these rules"
			restriction = &text
		}
		*entries = append(*entries, protocol.Setting{
			Key: key, Group: "Sandbox", Value: jsonTextString(fmt.Sprintf("%d row(s)", item.count)),
			Saved: jsonTextNull(), Source: "default", Scope: "user default",
			Application: "applied by an automatic restart", Restriction: restriction,
			Choices: settingsEmptyChoices(), Confirmation: nil, Kind: "action",
			Description: fmt.Sprintf("Open the %s list. A add, E edit, D delete, R reset this list, Esc back.", strings.ToLower(protocol.Title(key))),
			Default:     jsonTextNull(), MaxLength: 0, Order: 920 + uint32(order),
		})
	}
}

func settingsPushPathPermissions(config *Config, entries *[]protocol.Setting) {
	rows := CurrentDenyPaths(config.StateDir)
	items := []struct {
		list  string
		name  string
		count int
	}{
		{ListDenyRead, "Blocked paths", len(rows.DenyRead)},
		{ListDenyWrite, "Read-only paths", len(rows.DenyWrite)},
		{ListAllowExceptions, "Allowed exceptions", len(rows.AllowExceptions)},
		{ListWritableRoots, "Extra writable roots", len(rows.WritableRoots)},
	}
	for order, item := range items {
		*entries = append(*entries, protocol.Setting{
			Key: "permissions." + item.list, Group: "Sandbox",
			Value: jsonTextString(fmt.Sprintf("%d row(s)", item.count)), Saved: jsonTextNull(),
			Source: "default", Scope: "user default", Application: "applied by an automatic restart",
			Restriction: nil, Choices: settingsEmptyChoices(), Confirmation: nil, Kind: "action",
			Description: fmt.Sprintf("Open the %s list. A add, E edit, D delete, R reset every list, Esc back.", item.name),
			Default:     jsonTextNull(), MaxLength: 0, Order: 905 + uint32(order),
		})
	}
}

func settingsConfigEntry(config *Config, values map[string]jsontext.Value, key string) protocol.Setting {
	editable := editableKeys[key]
	value := settingsDisplayValue(config, values, key)
	var restriction *string
	if (key == "sandbox_network" || key == "sandbox_ssh_agent" || key == "sandbox_read_only_home" || key == "sandbox_scratch_mb") && config.Backend != "bubblewrap" {
		text := fmt.Sprintf("Not used by the %s backend; sandbox network, the SSH agent, the visible home, and the scratch limit apply only to Bubblewrap", config.Backend)
		restriction = &text
	} else if key == "clean_environment" && config.Backend != "none" {
		text := fmt.Sprintf("No effect on the %s backend. Sandboxes never inherit the host environment", config.Backend)
		restriction = &text
	} else if !editable {
		text := "Set through explicit launch configuration"
		restriction = &text
	}
	choices := protocol.Choices(key)
	if key == "modules" {
		choices = settingsChoiceStrings(shippedModuleNames())
	}
	description := protocol.Description(key)
	if key == "sandbox_cpu_map" {
		description = settingsCPUmapText()
	}
	return protocol.Setting{
		Key: key, Group: protocol.Group(key), Value: value, Saved: jsonTextNull(),
		Source: "active configuration", Scope: "user default", Application: settingsApplicationText(key),
		Restriction: restriction, Choices: choices, Confirmation: settingsConfirmationText(key),
		Kind: protocol.Kind(key), Description: description, Default: protocol.DefaultValue(key),
		MaxLength: uint(protocol.MaxLength(key)), Order: protocol.Order(key),
	}
}

func settingsPushApprovalPolicy(config *Config, entries *[]protocol.Setting) {
	key := "approval_policy"
	mode := LoadApprovalMode(config.StateDir)
	if config.ReadOnlyHost {
		mode = policy.ApprovalStrict
	}
	var restriction *string
	if config.ReadOnlyHost {
		text := "Read-only host inspection always uses strict"
		restriction = &text
	}
	confirmation := "off runs every guarded operation without a question, including dangerous writes and reads."
	*entries = append(*entries, protocol.Setting{
		Key: key, Group: protocol.Group(key), Value: jsonTextString(string(mode)),
		Saved: jsonTextNull(), Source: "approval policy file", Scope: "user default",
		Application: "immediate after Apply", Restriction: restriction,
		Choices: protocol.Choices(key), Confirmation: &confirmation,
		Kind: protocol.Kind(key), Description: protocol.Description(key),
		Default: protocol.DefaultValue(key), MaxLength: uint(protocol.MaxLength(key)),
		Order: protocol.Order("permission_mode"),
	})
}

func settingsPushYolo(config *Config, entries *[]protocol.Setting) {
	key := "yolo"
	var restriction *string
	if config.ReadOnlyHost {
		text := "Unavailable in read-only host inspection"
		restriction = &text
	}
	*entries = append(*entries, protocol.Setting{
		Key: key, Group: protocol.Group(key), Value: jsonTextBool(config.Yolo),
		Saved: jsonTextBool(config.Yolo), Source: "session setting", Scope: "this session",
		Application: "immediate after confirmation", Restriction: restriction,
		Choices: settingsEmptyChoices(), Confirmation: nil, Kind: "action",
		Description: protocol.Description(key), Default: jsonTextBool(false), MaxLength: 0, Order: 0,
	})
}

func settingsFieldEntry(key string, value jsontext.Value) protocol.Setting {
	return protocol.Setting{
		Key: key, Group: protocol.Group(key), Value: value, Saved: jsonTextNull(),
		Source: "active configuration", Scope: "user default",
		Application: "applied by an automatic restart", Restriction: nil,
		Choices: protocol.Choices(key), Confirmation: nil, Kind: protocol.Kind(key),
		Description: protocol.Description(key), Default: protocol.DefaultValue(key),
		MaxLength: uint(protocol.MaxLength(key)), Order: protocol.Order(key),
	}
}

func settingsPushRoles(config *Config, entries *[]protocol.Setting) {
	for order, key := range protocol.RoleKeys {
		entry := settingsFieldEntry(key, jsonTextString(RoleValue(config, key)))
		entry.Order = 900 + uint32(order)
		*entries = append(*entries, entry)
	}
}

func settingsPushPrune(config *Config, entries *[]protocol.Setting) {
	values := []jsontext.Value{
		jsonTextBool(config.ContextPrune.Enabled),
		jsonTextValue(uint64(config.ContextPrune.MaxChars)),
	}
	for index, key := range protocol.PruneKeys {
		entry := settingsFieldEntry(key, values[index])
		if config.StaleToolChars != nil {
			entry.Description = fmt.Sprintf("The stale_tool_chars = %d key in the configuration file wins over this row. %s",
				*config.StaleToolChars, entry.Description)
		}
		*entries = append(*entries, entry)
	}
}

func settingsPushGuard(config *Config, entries *[]protocol.Setting) {
	raw := jsonTextMembers(config.Permissions)
	for order, key := range protocol.GuardKeys {
		field := strings.TrimPrefix(key, "guard.")
		entry := settingsFieldEntry(key, raw[field].Clone())
		entry.Order = 910 + uint32(order)
		confirmation := fmt.Sprintf("A looser %s action lets the agent do more without your approval.", strings.ToLower(protocol.Title(key)))
		entry.Confirmation = &confirmation
		if config.ReadOnlyHost {
			text := "Read-only host inspection forces this value"
			entry.Restriction = &text
		} else if config.Backend == "none" && strings.HasSuffix(field, "_read") {
			text := "The none backend always allows these reads. Switch the sandbox to use this value"
			entry.Restriction = &text
		}
		*entries = append(*entries, entry)
	}
}

func settingsPushDefaultModels(config *Config, entries *[]protocol.Setting) {
	raw := jsonTextMembers(config.EffectiveDefaultModels())
	for index, key := range protocol.DefaultModelKeys {
		slot := strings.TrimPrefix(key, "default_models.")
		value := raw[slot].Clone()
		*entries = append(*entries, protocol.Setting{
			Key: key, Group: "Auth & Models", Value: value, Saved: jsonTextNull(),
			Source: "active configuration", Scope: "user default", Application: "new trusted launch",
			Restriction: nil, Choices: settingsEmptyChoices(), Confirmation: nil,
			Kind: protocol.Kind(key), Description: protocol.Description(key),
			Default: jsonTextNull(), MaxLength: 256, Order: uint32(index) + 1,
		})
	}
}

func settingsProxyReasoningChoices(config *Config) []jsontext.Value {
	choices := []jsontext.Value{jsonTextString("default")}
	var routeKind models.Kind
	routeModel := ""
	hasRoute := false
	if config.PinnedModel != nil {
		routeKind, routeModel, hasRoute = config.PinnedModel.Provider, config.PinnedModel.Model, true
	} else if config.APIProxy.ProviderModel != "current" {
		if route, err := ParseRoleRoute(config.APIProxy.ProviderModel); err == nil {
			routeKind, routeModel, hasRoute = route.Provider, route.Model, true
		}
	} else if config.Provider != nil {
		routeKind, routeModel, hasRoute = *config.Provider, config.ModelID(), true
	}
	if hasRoute {
		endpoint := config.EndpointFor(routeKind)
		if endpoint == nil && config.Provider != nil && *config.Provider == routeKind {
			endpoint = config.Endpoint
		}
		for _, level := range CachedReasoningLevelsForEndpoint(routeKind, config.StateDir, routeModel, endpoint) {
			choices = append(choices, jsonTextString(level.String()))
		}
	}
	return choices
}

func settingsPushProxy(config *Config, entries *[]protocol.Setting) {
	proxy := jsonTextMembers(config.APIProxy)
	enabledKey := "api_proxy.enabled"
	*entries = append(*entries, protocol.Setting{
		Key: enabledKey, Group: protocol.Group(enabledKey), Value: jsonTextBool(false),
		Saved: jsonTextNull(), Source: "shared listener state", Scope: "this session",
		Application: "immediate", Restriction: nil, Choices: settingsEmptyChoices(),
		Confirmation: nil, Kind: "action", Description: protocol.Description(enabledKey),
		Default: jsonTextNull(), MaxLength: 0, Order: 0,
	})
	for index, key := range protocol.ProxyKeys {
		field := strings.TrimPrefix(key, "api_proxy.")
		choices := protocol.Choices(key)
		if key == "api_proxy.reasoning_level" {
			choices = settingsProxyReasoningChoices(config)
		}
		*entries = append(*entries, protocol.Setting{
			Key: key, Group: protocol.Group(key), Value: proxy[field].Clone(), Saved: jsonTextNull(),
			Source: "active configuration", Scope: "user default", Application: "next proxy enable",
			Restriction: nil, Choices: choices, Confirmation: nil, Kind: protocol.Kind(key),
			Description: "Configure the local API proxy. Disable the proxy before edits.",
			Default:     protocol.DefaultValue(key), MaxLength: uint(protocol.MaxLength(key)),
			Order: uint32(index),
		})
	}
}

func settingsSkillSource(path string) string {
	if strings.HasPrefix(path, "builtin") {
		return "Built-in"
	}
	if filepath.IsAbs(path) {
		return "Global"
	}
	return "Workspace / configured"
}

func settingsSkillInvocation(enabled, userVisible, modelInvocable bool, description string) string {
	if !enabled {
		return "inactive"
	}
	if strings.HasPrefix(description, "Unavailable:") {
		return "unavailable"
	}
	if modelInvocable {
		return "agent"
	}
	if userVisible {
		return "manual"
	}
	return "inactive"
}

func settingsPushSkills(config *Config, entries *[]protocol.Setting) {
	skills, err := skillInventory(config)
	if err != nil {
		*entries = append(*entries, protocol.Setting{
			Key: "skills.discovery_error", Group: protocol.Group("skills.row"),
			Value: jsonTextString(err.Error()), Saved: jsonTextNull(), Source: "discovery",
			Scope: "user default", Application: "reload after repair",
			Restriction: stringPointer("Repair the skill files or permissions before discovery."),
			Choices:     settingsEmptyChoices(), Confirmation: nil, Kind: "string",
			Description: "Skill discovery failed. No permissions were bypassed.",
			Default:     jsonTextNull(), MaxLength: 4096, Order: 0,
		})
		return
	}
	for index, skill := range skills {
		source := settingsSkillSource(skill.Path)
		preference := skillPreference(config, skill.Name)
		invocation := settingsSkillInvocation(preference.Enabled, preference.UserVisible, skill.ModelInvocable, skill.Description)
		*entries = append(*entries, protocol.Setting{
			Key: fmt.Sprintf("skills.%s.invocation", skill.Name), Group: protocol.Group("skills.row"),
			Value: jsonTextString(invocation), Saved: jsonTextNull(), Source: source,
			Scope: "user default", Application: "current runtime",
			Restriction: stringPointer("Effective invocation is determined by the running configuration, frontmatter, and file verification. It is not a file-access permission."),
			Choices:     settingsEmptyChoices(), Confirmation: nil, Kind: "read-only",
			Description: "Current invocation access. Saved preferences apply at the next trusted launch. File-reading tools have separate sandbox and approval rules.",
			Default:     jsonTextNull(), MaxLength: 0, Order: uint32(index)*4 + 3,
		})
		fields := []struct {
			field string
			value bool
			label string
			order uint32
		}{
			{"enabled", preference.Enabled, "Active", 0},
			{"user_visible", preference.UserVisible, "User visible", 2},
			{"agent_visible", preference.AgentVisible, "Visible to agent", 1},
		}
		for _, item := range fields {
			*entries = append(*entries, protocol.Setting{
				Key: fmt.Sprintf("skills.%s.%s", skill.Name, item.field), Group: protocol.Group("skills.row"),
				Value: jsonTextBool(item.value), Saved: jsonTextNull(), Source: source,
				Scope: "user default", Application: "next trusted launch", Restriction: nil,
				Choices: settingsEmptyChoices(), Confirmation: nil, Kind: "boolean",
				Description: fmt.Sprintf("%s — %s [%s]. Visibility never overrides explicit invocation requirements. %s", skill.Name, item.label, source, skill.Description),
				Default:     jsonTextBool(item.field != "agent_visible"), MaxLength: 64,
				Order: uint32(index)*4 + item.order,
			})
		}
	}
}

func stringPointer(text string) *string { return &text }

func settingsPushGit(config *Config, entries *[]protocol.Setting) {
	resolved := ResolveGitIdentity(config.Workspace, config.Git)
	sourceText := func(source *GitSource) string {
		if source == nil {
			return "inherit (not configured)"
		}
		if *source == GitLocal {
			return "inherited from local"
		}
		return "inherited from global"
	}
	type gitRow struct {
		key        string
		value      *string
		origin     *GitSource
		overridden bool
		resolved   *string
	}
	var nameOrigin, emailOrigin *GitSource
	if resolved.NameInherited != nil {
		nameOrigin = &resolved.NameInherited.Source
	}
	if resolved.EmailInherited != nil {
		emailOrigin = &resolved.EmailInherited.Source
	}
	rows := []gitRow{
		{"git.name", config.Git.Name, nameOrigin, config.Git.Name != nil, resolved.Name},
		{"git.email", config.Git.Email, emailOrigin, config.Git.Email != nil, resolved.Email},
	}
	for index, row := range rows {
		value := jsonTextNull()
		if row.value != nil {
			value = jsonTextString(*row.value)
		}
		source := sourceText(row.origin)
		if row.overridden {
			source = "agent override"
		}
		resolvedText := "empty or unavailable"
		if row.resolved != nil && *row.resolved != "" {
			resolvedText = *row.resolved
		}
		*entries = append(*entries, protocol.Setting{
			Key: row.key, Group: protocol.Group(row.key), Value: value, Saved: jsonTextNull(),
			Source: source, Scope: "user default", Application: "next agent shell restart",
			Restriction: nil, Choices: settingsEmptyChoices(), Confirmation: nil, Kind: "text",
			Description: fmt.Sprintf("%s Resolved value: %s.", protocol.Description(row.key), resolvedText),
			Default:     jsonTextNull(), MaxLength: uint(protocol.MaxLength(row.key)), Order: uint32(index),
		})
	}
}

func settingsPushInterface(entries *[]protocol.Setting) {
	for _, key := range protocol.InterfaceKeys {
		def := protocol.DefaultValue(key)
		*entries = append(*entries, protocol.Setting{
			Key: key, Group: "Interface", Value: def.Clone(), Saved: jsonTextNull(),
			Source: "default", Scope: "user default", Application: "immediate after Apply",
			Restriction: nil, Choices: protocol.Choices(key), Confirmation: nil,
			Kind: protocol.Kind(key), Description: protocol.Description(key),
			Default: def, MaxLength: uint(protocol.MaxLength(key)), Order: protocol.Order(key),
		})
	}
}

// HiddenKeys are configuration keys that the settings page leaves out.
var HiddenKeys = []string{
	"writable_roots", "permission_mode", "tool_approvals", "default_models",
	"stale_tool_chars", "script", "endpoint", "endpoints", "roles", "role_sources",
	"context_prune",
}

// SettingsInventory lists every setting for the trusted settings page.
func SettingsInventory(config *Config) protocol.SettingsSnapshot {
	values := jsonTextMembers(config)
	entries := []protocol.Setting{}
	for _, key := range protocol.ConfigKeys {
		if strings.HasPrefix(key, "git.") || slices.Contains(HiddenKeys, key) {
			continue
		}
		entries = append(entries, settingsConfigEntry(config, values, key))
	}
	settingsPushComponents(config, &entries)
	settingsPushApprovalPolicy(config, &entries)
	settingsPushYolo(config, &entries)
	settingsPushRoles(config, &entries)
	settingsPushPrune(config, &entries)
	settingsPushGuard(config, &entries)
	settingsPushGit(config, &entries)
	settingsPushDefaultModels(config, &entries)
	settingsPushProxy(config, &entries)
	settingsPushSkills(config, &entries)
	settingsPushInterface(&entries)
	settingsPushPathPermissions(config, &entries)
	settingsPushGuardLists(config, &entries)
	for order, name := range protocol.ExtensionNames {
		key := "extensions." + name
		enabled := protocol.Setting{
			Key: key, Group: "Extensions", Value: jsonTextBool(config.Extensions.Enabled(name)),
			Saved: jsonTextNull(), Source: "active configuration", Scope: "user default",
			Application: "applies now; automatic installation runs at startup", Restriction: nil,
			Choices: settingsEmptyChoices(), Confirmation: nil, Kind: "boolean",
			Description: protocol.ExtensionDescription(name), Default: jsonTextBool(protocol.DefaultExtensionPreferences().Enabled(name)),
			MaxLength: 0, Order: uint32(order),
		}
		installed := enabled
		installed.Key = key + ".installed"
		installed.Value = jsonTextBool(ExtensionInstalled(name, config.Workspace))
		installed.Kind = "status"
		installed.Restriction = stringPointer("Installation status is read-only. Use i to install.")
		installed.Default = jsonTextNull()
		entries = append(entries, installed, enabled)
	}
	return protocol.SettingsSnapshot{Revision: 0, Entries: entries}
}
