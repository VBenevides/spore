package protocol

import (
	_ "embed"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"maps"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"unicode"
)

// hiddenTools work, but no menu offers them. A setting that names them stays
// valid.
var hiddenTools = []string{"ast_search", "lsp", "debugger", "code_worker", "todo", "delegate", "checks", "discover_tools", "resources"}

// Tool names in the order of validation and menus.
var (
	MinimalToolChoices  = []string{"read", "search", "write", "edit", "bash", "jobs", "service"}
	OptionalToolChoices = []string{
		"discover_resources", "browser_use", "computer_use",
		"ask_user_question", "mcp", "web_search",
	}
	ToolChoices  = slices.Concat(MinimalToolChoices, OptionalToolChoices)
	DefaultTools = []string{
		"read", "search", "write", "edit", "bash", "jobs", "service", "discover_resources",
		"web_search", "ask_user_question",
	}
)

// Groups are the settings tabs in display order.
var Groups = []string{
	"General", "Auth & Models", "AI Capabilities", "Sandbox",
	"Interface", "Compaction", "API Proxy", "Extensions",
}

// ConfigKeys are the keys of the configuration file.
var ConfigKeys = []string{
	"pinned_model",
	"workspace",
	"backend",
	"container_image",
	"quota",
	"sandbox_scan_limit",
	"sandbox_network",
	"sandbox_ssh_agent",
	"sandbox_read_only_home",
	"sandbox_cpu_map",
	"sandbox_cpu_cores",
	"sandbox_cpu_list",
	"sandbox_memory_mb",
	"sandbox_scratch_mb",
	"credentials_aws",
	"credentials_gcloud",
	"credentials_kubernetes",
	"mode",
	"permission_mode",
	"auto_resume",
	"profile",
	"provider",
	"default_models",
	"fallback",
	"adhd",
	"reasoning_trace",
	"clean_environment",
	"provider_retries",
	"provider_rotation",
	"auto_continue_on_quota",
	"job_budget_ms",
	"reasoning_effort",
	"compact_reserve_tokens",
	"compact_threshold_percent",
	"compact_after_tokens",
	"compact_keep_recent_tokens",
	"compact_summary_tokens",
	"context_prune",
	"stale_tool_chars",
	"instruction_files",
	"deferred_tools",
	"defer_optional_tools",
	"web_network",
	"browser_downloads",
	"tool_approvals",
	"resources",
	"model",
	"roles",
	"endpoint",
	"read_only_roots",
	"writable_roots",
	"shell_environment",
	"shell_home",
	"state_dir",
	"session_retention_days",
	"archived_tool_limit_kb",
	"git.name",
	"git.email",
	"tools",
	"delegation_enabled",
	"max_subagents",
	"prewalk",
	"prewalk_into",
	"advisor",
	"modules",
	"project_trust",
	"post_edit_diagnostics",
	"background_checks",
	"script",
	"agent_backend",
	"resource_loading_enabled",
}

// Keys that have special rules.
var (
	StorageKeys      = []string{"session_retention_days", "archived_tool_limit_kb"}
	QuotaFields      = []string{"max_processes", "memory_bytes", "cpu_millis", "tmp_bytes"}
	PruneKeys        = []string{"context_prune.enabled", "context_prune.max_chars"}
	GuardKeys        = []string{"guard.outside_read", "guard.outside_write", "guard.outside_shell", "guard.bash_default", "guard.protected_read", "guard.protected_write"}
	DefaultModelKeys = prefixed("default_models.", "primary", "secondary", "tertiary", "quaternary", "quinary", "senary", "septenary")
	RoleKeys         = prefixed("roles.", "general", "default", "smol", "slow", "plan", "commit", "vision", "task", "advisor")
	InterfaceKeys    = prefixed("interface.", "composer_mode", "composer_line_numbers", "colors", "theme", "tool_details", "footer_details", "status_preset", "status_segments")
)

func prefixed(prefix string, names ...string) []string {
	for i := range names {
		names[i] = prefix + names[i]
	}
	return names
}

// Fixed choices and defaults.
var (
	ThemeChoices          = []string{"dark", "light", "system", "none", "ascii", "custom"}
	ApprovalPolicies      = []string{"off", "lax", "strict"}
	StatusPresets         = []string{"compact", "full", "minimal", "custom"}
	StatusSegments        = []string{"mode", "provider", "model", "quota", "cache_hit", "ctx", "cache", "tokens", "rate", "cost"}
	DefaultStatusSegments = []string{"mode", "model", "quota", "cache_hit", "ctx", "tokens", "rate", "cost"}
	statusAliases         = map[string]string{
		"context": "ctx", "cache-hit": "cache_hit", "cachehit": "cache_hit", "cache-read": "cache",
		"cache-write": "cache", "cached": "cache", "throughput": "rate", "tps": "rate",
	}
	cpuMaps        = []string{"first", "last", "random", "custom"}
	thinkingLevels = []string{"none", "minimal", "low", "medium", "high", "xhigh", "max"}
)

// Numeric defaults that other packages share.
const (
	DefaultSessionRetentionDays = 7
	DefaultSandboxScratchMB     = 10_240
	DefaultArchivedToolLimitKB  = 32
	DefaultCompactAfterTokens   = 0
)

// RoleSources lists what a role can follow. The first entry is the default.
func RoleSources(key string) []string {
	sources := []string{"general", "current", "primary", "secondary", "tertiary", "quaternary", "quinary", "senary", "septenary"}
	if key == "roles.general" {
		return sources[1:]
	}
	return sources
}

// restartKeys are the settings that a fresh process must pick up, in addition
// to the model, role, prune, guard, and skill keys.
var restartKeys = []string{
	"agent_backend",
	"git.name",
	"git.email",
	"pinned_model",
	"default_models",
	"workspace",
	"backend",
	"container_image",
	"quota",
	"sandbox_scan_limit",
	"sandbox_network",
	"sandbox_ssh_agent",
	"sandbox_read_only_home",
	"sandbox_cpu_map",
	"sandbox_cpu_cores",
	"sandbox_cpu_list",
	"sandbox_memory_mb",
	"sandbox_scratch_mb",
	"credentials_aws",
	"credentials_gcloud",
	"credentials_kubernetes",
	"permission_mode",
	"auto_resume",
	"profile",
	"provider",
	"fallback",
	"adhd",
	"reasoning_trace",
	"clean_environment",
	"provider_retries",
	"provider_rotation",
	"auto_continue_on_quota",
	"reasoning_effort",
	"context_prune",
	"stale_tool_chars",
	"instruction_files",
	"deferred_tools",
	"defer_optional_tools",
	"web_network",
	"browser_downloads",
	"tool_approvals",
	"resources",
	"model",
	"roles",
	"endpoint",
	"read_only_roots",
	"writable_roots",
	"shell_environment",
	"shell_home",
	"tools",
	"delegation_enabled",
	"max_subagents",
	"prewalk",
	"prewalk_into",
	"advisor",
	"modules",
	"project_trust",
	"post_edit_diagnostics",
	"background_checks",
	"script",
	"resource_loading_enabled",
}

// RestartKeys returns the changed settings that need a restart, sorted.
func RestartKeys(changes map[string]jsontext.Value) []string {
	var keys []string
	for _, key := range slices.Sorted(maps.Keys(changes)) {
		if strings.HasPrefix(key, "skills.") || slices.ContainsFunc(
			[][]string{restartKeys, DefaultModelKeys, RoleKeys, PruneKeys, GuardKeys},
			func(set []string) bool { return slices.Contains(set, key) }) {
			keys = append(keys, key)
		}
	}
	return keys
}

// CanonicalStatusSegment resolves a segment name or a documented alias.
func CanonicalStatusSegment(name string) (string, bool) {
	name = asciiLower(strings.TrimSpace(name))
	if slices.Contains(StatusSegments, name) {
		return name, true
	}
	segment, ok := statusAliases[name]
	return segment, ok
}

func asciiLower(s string) string {
	b := []byte(s)
	for i, c := range b {
		if c >= 'A' && c <= 'Z' {
			b[i] = c + 'a' - 'A'
		}
	}
	return string(b)
}

// SettingsUpdate changes saved settings. A null value restores a default.
type SettingsUpdate struct {
	Revision uint64                    `json:"revision"`
	Changes  map[string]jsontext.Value `json:"changes"`
}

func (SettingsUpdate) closed() {}

// UnmarshalJSON keeps null values in Changes.
func (u *SettingsUpdate) UnmarshalJSON(data []byte) error {
	var raw struct {
		Revision *uint64        `json:"revision"`
		Changes  jsontext.Value `json:"changes"`
	}
	if err := json.Unmarshal(data, &raw, json.RejectUnknownMembers(true)); err != nil {
		return err
	}
	if raw.Revision == nil || raw.Changes.Kind() != '{' {
		return errors.New("a settings update needs revision and changes")
	}
	changes := map[string]jsontext.Value{}
	if err := json.Unmarshal(raw.Changes, &changes); err != nil {
		return err
	}
	*u = SettingsUpdate{*raw.Revision, changes}
	return nil
}

// Validate checks the closed settings schema.
func (u SettingsUpdate) Validate() error {
	if len(u.Changes) == 0 || len(u.Changes) > 16 {
		return errors.New("expected 1 to 16 settings")
	}
	for _, key := range slices.Sorted(maps.Keys(u.Changes)) {
		value := u.Changes[key]
		if value.Kind() == 'n' {
			if slices.Contains(resettable, key) || slices.Contains(RoleKeys, key) ||
				slices.Contains(PruneKeys, key) || slices.Contains(GuardKeys, key) {
				continue
			}
			return errors.New("this setting has no restorable default")
		}
		if !validValue(key, value) {
			return errors.New("unknown, read-only, or invalid setting")
		}
	}
	return nil
}

var resettable = []string{
	"clean_environment", "reasoning_trace", "agent_backend", "auto_resume", "container_image",
	"extensions.typst", "extensions.ouro", "extensions.browser", "interface.composer_mode",
	"interface.composer_line_numbers", "pinned_model", "api_proxy.port",
	"api_proxy.provider_model", "api_proxy.reasoning_level", "api_proxy.compatibility",
	"api_proxy.max_body_bytes", "default_models.primary", "default_models.secondary",
	"default_models.tertiary", "default_models.quaternary", "default_models.quinary",
	"default_models.senary", "default_models.septenary", "provider", "fallback", "adhd", "model",
	"backend", "mode", "permission_mode", "tools", "defer_optional_tools", "delegation_enabled",
	"max_subagents", "reasoning_effort", "interface.colors", "interface.theme",
	"interface.tool_details", "interface.footer_details", "interface.status_preset",
	"interface.status_segments", "provider_retries", "provider_rotation",
	"auto_continue_on_quota", "job_budget_ms", "compact_reserve_tokens",
	"compact_threshold_percent", "compact_after_tokens", "compact_keep_recent_tokens",
	"compact_summary_tokens", "sandbox_network", "sandbox_ssh_agent", "web_network", "browser_downloads",
	"sandbox_read_only_home", "sandbox_cpu_map", "sandbox_cpu_cores", "sandbox_cpu_list",
	"sandbox_memory_mb", "sandbox_scratch_mb", "credentials_aws", "credentials_gcloud",
	"credentials_kubernetes", "read_only_roots", "writable_roots", "session_retention_days",
	"archived_tool_limit_kb", "git.name", "git.email",
}

func stringValue(value jsontext.Value) (text string, ok bool) {
	if value.Kind() != '"' || json.Unmarshal(value, &text) != nil {
		return "", false
	}
	return text, true
}

// uintValue reads a non-negative integer. A fraction or exponent is not one.
func uintValue(value jsontext.Value) (uint64, bool) {
	number, err := strconv.ParseUint(string(value), 10, 64)
	return number, err == nil
}

func isBool(value jsontext.Value) bool { return value.Kind() == 't' || value.Kind() == 'f' }

func inRange(value jsontext.Value, low, high uint64) bool {
	number, ok := uintValue(value)
	return ok && number >= low && number <= high
}

func isOneOf(value jsontext.Value, choices []string) bool {
	text, ok := stringValue(value)
	return ok && slices.Contains(choices, text)
}

func textValue(value jsontext.Value, valid func(string) bool) bool {
	text, ok := stringValue(value)
	return ok && valid(text)
}

// listValue requires a bounded array of unique, valid strings.
func listValue(value jsontext.Value, max int, valid func(string) bool) ([]string, bool) {
	var items []jsontext.Value
	if value.Kind() != '[' || json.Unmarshal(value, &items) != nil || len(items) > max {
		return nil, false
	}
	list := make([]string, 0, len(items))
	for _, item := range items {
		text, ok := stringValue(item)
		if !ok || !valid(text) || slices.Contains(list, text) {
			return nil, false
		}
		list = append(list, text)
	}
	return list, true
}

func objectValue(value jsontext.Value) (map[string]jsontext.Value, bool) {
	var object map[string]jsontext.Value
	if value.Kind() != '{' || json.Unmarshal(value, &object) != nil {
		return nil, false
	}
	return object, true
}

func hasControl(s string) bool { return strings.ContainsFunc(s, unicode.IsControl) }

func only(s, allowed string) bool {
	return !strings.ContainsFunc(s, func(r rune) bool { return !strings.ContainsRune(allowed, r) })
}

const (
	lowerDigits = "abcdefghijklmnopqrstuvwxyz0123456789"
	alnum       = lowerDigits + "ABCDEFGHIJKLMNOPQRSTUVWXYZ"
)

func modelName(model string) bool { return model != "" && len(model) <= 256 && !hasControl(model) }

// mcpTool matches mcp__<server>__<tool> with bounded characters.
func mcpTool(name string) bool {
	rest, ok := strings.CutPrefix(name, "mcp__")
	server, tool, found := strings.Cut(rest, "__")
	return ok && found && server != "" && len(server) <= 64 && tool != "" && len(tool) <= 64 &&
		only(server, alnum+"_") && only(tool, alnum+"_-")
}

func validValue(key string, value jsontext.Value) bool {
	text, isText := stringValue(value)
	switch {
	case strings.HasPrefix(key, "skills."):
		return validSkillFlag(key, value)
	case slices.Contains(ProxyKeys, key):
		return validProxyValue(key, value)
	case slices.Contains(DefaultModelKeys, key):
		return validDefaultModel(value)
	case slices.Contains(RoleKeys, key):
		// Empty removes the role. The harness checks the route.
		return isText && len(text) <= 512
	case slices.Contains(GuardKeys, key):
		return isOneOf(value, []string{"allow", "ask", "deny"})
	case strings.HasPrefix(key, "interface."):
		return validInterfaceValue(key, value)
	}
	switch key {
	case "agent_backend":
		return isOneOf(value, []string{"spore-slim", "spore-regular", "pi-rewrite", "pi-native", "spore-native"})
	case "provider":
		return isText && KnownProvider(text)
	case "model":
		return isText && text != "" && len(text) <= MaxLength("model") && !hasControl(text)
	case "pinned_model":
		provider, model, ok := strings.Cut(text, "/")
		return isText && ok && len(text) <= 512 && !hasControl(text) && KnownProvider(provider) && model != "" && len(model) <= 256
	case "fallback":
		return isText && len(text) <= MaxLength("fallback") && validFallbackRoute(text)
	case "reasoning_effort":
		return isOneOf(value, thinkingLevels)
	case "delegation_enabled", "provider_rotation", "auto_continue_on_quota", "sandbox_network",
		"sandbox_ssh_agent", "web_network", "browser_downloads", "sandbox_read_only_home", "clean_environment",
		"credentials_aws", "credentials_gcloud", "credentials_kubernetes", "context_prune.enabled",
		"extensions.typst", "extensions.ouro", "extensions.browser", "adhd", "auto_resume", "reasoning_trace",
		"defer_optional_tools":
		return isBool(value)
	case "max_subagents":
		return inRange(value, 1, 8)
	case "tools":
		return validTools(value)
	case "modules":
		_, ok := listValue(value, 32, func(name string) bool {
			return name != "" && len(name) <= 64 && only(name, lowerDigits+"_-")
		})
		return ok
	case "container_image":
		// Empty clears the image. The runtime applies the same character set.
		return isText && len(text) <= 256 && !strings.HasPrefix(text, "-") && only(text, alnum+"/._:@-")
	case "backend":
		return isOneOf(value, validBackends)
	case "mode":
		return isOneOf(value, []string{"plan", "exec", "ask", "act"})
	case "approval_policy":
		return isOneOf(value, ApprovalPolicies)
	case "permission_mode":
		return isOneOf(value, []string{"strict", "guarded", "permissive", "yolo"})
	case "sandbox_cpu_map":
		return isOneOf(value, cpuMaps)
	case "sandbox_cpu_cores":
		return inRange(value, 0, 256)
	case "sandbox_cpu_list":
		return isText && len(text) <= MaxLength(key) && only(text, "0123456789,- ")
	case "sandbox_memory_mb":
		return inRange(value, 0, 0) || inRange(value, 64, 1_048_576)
	case "sandbox_scratch_mb":
		return inRange(value, 0, 0) || inRange(value, 64, 16_777_216)
	case "read_only_roots", "writable_roots":
		_, ok := listValue(value, 32, func(path string) bool {
			return len(path) <= 4096 && filepath.IsAbs(path) && !hasControl(path)
		})
		return ok
	case "quota":
		quota, ok := objectValue(value)
		for field, number := range quota {
			ok = ok && slices.Contains(QuotaFields, field) && inRange(number, 1, 1<<64-1)
		}
		return ok
	case "context_prune.max_chars":
		return inRange(value, 256, 16_384)
	case "git.name":
		name := strings.TrimSpace(text)
		return isText && len(name) <= 256 && !hasControl(name)
	case "git.email":
		return isText && validGitEmail(strings.TrimSpace(text))
	case "job_budget_ms":
		_, ok := uintValue(value)
		return ok
	case "session_retention_days":
		return inRange(value, 0, 365)
	case "archived_tool_limit_kb":
		return inRange(value, 0, 1_024)
	case "compact_reserve_tokens", "compact_after_tokens", "compact_keep_recent_tokens":
		return inRange(value, 0, 1_000_000)
	case "compact_threshold_percent":
		return inRange(value, 1, 100)
	case "compact_summary_tokens":
		return inRange(value, 0, 32_768)
	}
	// shell_environment and shell_home come only from trusted configuration.
	return false
}

func validInterfaceValue(key string, value jsontext.Value) bool {
	switch key {
	case "interface.composer_mode":
		return isOneOf(value, []string{"default", "vim"})
	case "interface.theme":
		return isOneOf(value, ThemeChoices)
	case "interface.status_preset":
		return isOneOf(value, StatusPresets)
	case "interface.status_segments":
		var seen []string
		_, ok := listValue(value, len(StatusSegments), func(name string) bool {
			segment, ok := CanonicalStatusSegment(name)
			fresh := ok && !slices.Contains(seen, segment)
			seen = append(seen, segment)
			return fresh
		})
		return ok
	}
	return slices.Contains(InterfaceKeys, key) && isBool(value)
}

func validSkillFlag(key string, value jsontext.Value) bool {
	rest := strings.TrimPrefix(key, "skills.")
	dot := strings.LastIndexByte(rest, '.')
	if dot < 0 {
		return false
	}
	name, field := rest[:dot], rest[dot+1:]
	return isASCIIName(name, 64) && slices.Contains([]string{"enabled", "agent_visible", "user_visible"}, field) && isBool(value)
}

func validGitEmail(email string) bool {
	if email == "" {
		return true
	}
	local, domain, ok := strings.Cut(email, "@")
	return ok && local != "" && domain != "" && !strings.Contains(domain, "@") && len(email) <= 254 &&
		!strings.ContainsFunc(email, func(r rune) bool { return unicode.IsSpace(r) || unicode.IsControl(r) })
}

func validTools(value jsontext.Value) bool {
	tools, ok := listValue(value, 64, func(name string) bool {
		return slices.Contains(ToolChoices, name) || slices.Contains(hiddenTools, name) || mcpTool(name)
	})
	has := func(name string) bool { return slices.Contains(tools, name) }
	return ok && (!has("checks") || has("jobs") && has("bash")) && (!has("jobs") && !has("service") || has("bash"))
}

func validDefaultModel(value jsontext.Value) bool {
	route, ok := objectValue(value)
	if !ok {
		return false
	}
	for key := range route {
		if key != "provider" && key != "model" && key != "thinking" {
			return false
		}
	}
	thinking, present := route["thinking"]
	return textValue(route["provider"], KnownProvider) && textValue(route["model"], modelName) &&
		(!present || thinking.Kind() == 'n' || isOneOf(thinking, thinkingLevels))
}

// DisplayValue renders one setting value for a single row, never as raw JSON.
func DisplayValue(value jsontext.Value) string {
	switch value.Kind() {
	case 'n', 0:
		return "none"
	case '"':
		text, _ := stringValue(value)
		return text
	case '[':
		var items []jsontext.Value
		if json.Unmarshal(value, &items) != nil || len(items) == 0 {
			return "none"
		}
		parts := make([]string, len(items))
		for i, item := range items {
			parts[i] = DisplayValue(item)
		}
		return strings.Join(parts, ", ")
	case '{':
		fields, _ := objectValue(value)
		provider, hasProvider := stringValue(fields["provider"])
		model, hasModel := stringValue(fields["model"])
		if hasProvider && hasModel {
			thinking, ok := stringValue(fields["thinking"])
			if !ok {
				thinking = "default"
			}
			return provider + "/" + model + " - " + thinking
		}
		if len(fields) == 0 {
			return "none"
		}
		var parts []string
		for _, name := range slices.Sorted(maps.Keys(fields)) {
			parts = append(parts, name+": "+DisplayValue(fields[name]))
		}
		return strings.Join(parts, " · ")
	}
	text, err := Canonical(value)
	if err != nil {
		return string(value)
	}
	return string(text)
}

// Setting is one row of a settings snapshot.
type Setting struct {
	Key         string           `json:"key"`
	Group       string           `json:"group"`
	Value       jsontext.Value   `json:"value"`
	Saved       jsontext.Value   `json:"saved" wire:"default"`
	Source      string           `json:"source"`
	Scope       string           `json:"scope"`
	Application string           `json:"application"`
	Restriction *string          `json:"restriction"`
	Choices     []jsontext.Value `json:"choices"`
	// Confirmation is explanatory text. It grants nothing.
	Confirmation *string        `json:"confirmation"`
	Kind         string         `json:"kind" wire:"default"`
	Description  string         `json:"description" wire:"default"`
	Default      jsontext.Value `json:"default" wire:"default"`
	MaxLength    uint           `json:"max_length" wire:"default"`
	Order        uint32         `json:"order" wire:"default"`
}

// SettingsSnapshot is every setting at one revision.
type SettingsSnapshot struct {
	Revision uint64    `json:"revision"`
	Entries  []Setting `json:"entries"`
}

type settingMeta struct {
	Kind        string           `json:"kind"`
	Description string           `json:"description"`
	Title       string           `json:"title"`
	MaxLength   uint             `json:"max_length"`
	Order       uint32           `json:"order"`
	Default     jsontext.Value   `json:"default"`
	Group       string           `json:"group"`
	Choices     []jsontext.Value `json:"choices"`
}

//go:embed settings_table.json
var settingsTableJSON []byte

var settingsTable = func() map[string]settingMeta {
	var table map[string]settingMeta
	if err := json.Unmarshal(settingsTableJSON, &table); err != nil {
		panic(err)
	}
	return table
}()

// meta returns the table row of key, or the rules for an unlisted key.
func meta(key string) settingMeta {
	if row, ok := settingsTable[key]; ok {
		return row
	}
	row := settingMeta{
		Kind: "read-only", Description: "Read-only launch configuration.", Title: fallbackTitle(key),
		MaxLength: 128, Order: 900, Default: jsontext.Value("null"), Group: fallbackGroup(key),
		Choices: []jsontext.Value{},
	}
	if strings.HasPrefix(key, "auth.") {
		row.Kind, row.Description = "status", "Credential presence only. Secrets never enter settings."
	}
	return row
}

func fallbackTitle(key string) string {
	if route, ok := strings.CutPrefix(key, "auth."); ok && strings.HasPrefix(route, EndpointPrefix) {
		return route
	}
	if role, ok := strings.CutPrefix(key, "roles."); ok {
		return "Role: " + role
	}
	text := []byte(strings.NewReplacer(".", " ", "_", " ").Replace(key))
	if len(text) > 0 && text[0] >= 'a' && text[0] <= 'z' {
		text[0] -= 'a' - 'A'
	}
	return string(text)
}

func fallbackGroup(key string) string {
	for _, rule := range []struct{ prefix, group string }{
		{"extensions.", "Extensions"}, {"agent_components.", "General"}, {"skills.", "AI Capabilities"},
		{"api_proxy.", "API Proxy"}, {"git.", "General"}, {"permissions.", "Sandbox"}, {"interface.", "Interface"},
	} {
		if strings.HasPrefix(key, rule.prefix) {
			return rule.group
		}
	}
	return "AI Capabilities"
}

// Kind is the editor type of a setting.
func Kind(key string) string { return meta(key).Kind }

// Description explains a setting.
func Description(key string) string { return meta(key).Description }

// Title is the row label of a setting.
func Title(key string) string { return meta(key).Title }

// MaxLength is the longest text that the editor accepts.
func MaxLength(key string) int { return int(meta(key).MaxLength) }

// Order is the position of a setting in its tab.
func Order(key string) uint32 { return meta(key).Order }

// DefaultValue is the factory value. It is null when there is none.
func DefaultValue(key string) jsontext.Value { return meta(key).Default.Clone() }

// Group is the tab of a setting.
func Group(key string) string { return meta(key).Group }

// Choices are the fixed values of a setting.
func Choices(key string) []jsontext.Value {
	choices := slices.Clone(meta(key).Choices)
	for i := range choices {
		choices[i] = choices[i].Clone()
	}
	return choices
}
