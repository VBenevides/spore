package harness

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const maxDenyRows = 32

func requireStateRows(paths *policy.DenyPaths, state string) string {
	anchored := [2][]string{{}, {}}
	for i, rows := range [2][]string{policy.StateDenyRead, policy.StateDenyWrite} {
		for _, row := range rows {
			anchored[i] = append(anchored[i], state+"/"+row)
		}
	}
	complete := [2][]string{append([]string{}, paths.DenyRead...), append([]string{}, paths.DenyWrite...)}
	for i := range complete {
		seen := map[string]bool{}
		kept := complete[i][:0]
		for _, row := range complete[i] {
			if !seen[row] {
				seen[row] = true
				kept = append(kept, row)
			}
		}
		for _, row := range anchored[i] {
			if !slices.Contains(kept, row) {
				kept = append(kept, row)
			}
		}
		complete[i] = kept
	}
	if len(complete[0]) > maxDenyRows || len(complete[1]) > maxDenyRows {
		*paths = policy.DefaultDenyPaths()
		return "Path permissions: using the built-in defaults. Saved denial lists leave no room for mandatory state protections. Remove redundant rows before retrying."
	}
	paths.DenyRead = complete[0]
	paths.DenyWrite = complete[1]
	return ""
}

// DenyPaths returns the hard path rules and an optional notice.
func (c *Config) DenyPaths() (policy.DenyPaths, string) {
	if c.Yolo {
		return policy.DenyPaths{DenyRead: []string{}, DenyWrite: []string{}, AllowExceptions: []string{}, WritableRoots: []string{}}, ""
	}
	paths, err := policy.LoadDenyPaths(c.StateDir)
	notice := ""
	if err != nil {
		paths = policy.DefaultDenyPaths()
		notice = "Path permissions: using the built-in defaults. " + err.Error() + "."
	}
	state := strings.TrimRight(c.StateDir, "/")
	if reason := requireStateRows(&paths, state); reason != "" {
		notice = reason
	}
	c.allowCredentials(&paths)
	for _, item := range []struct {
		list *[]string
		rows []string
	}{
		{&paths.DenyRead, policy.StateDenyRead},
		{&paths.DenyWrite, policy.StateDenyWrite},
	} {
		for _, row := range item.rows {
			anchored := state + "/" + row
			if !slices.Contains(*item.list, anchored) && len(*item.list) < maxDenyRows {
				*item.list = append(*item.list, anchored)
			}
		}
	}
	return paths, notice
}

func (c *Config) allowCredentials(paths *policy.DenyPaths) {
	for _, item := range []struct {
		enabled bool
		rows    []string
	}{
		{c.CredentialsAWS, credentialPaths["aws"]},
		{c.CredentialsGCloud, credentialPaths["gcloud"]},
		{c.CredentialsKubernetes, credentialPaths["kubernetes"]},
	} {
		if !item.enabled {
			continue
		}
		for _, row := range item.rows {
			if !slices.Contains(paths.AllowExceptions, row) && len(paths.AllowExceptions) < maxDenyRows {
				paths.AllowExceptions = append(paths.AllowExceptions, row)
			}
		}
	}
}

// AllWritableRoots combines the configured and saved extra writable roots.
func (c *Config) AllWritableRoots() []string {
	roots := append([]string{}, c.WritableRoots...)
	paths, _ := c.DenyPaths()
	for _, row := range paths.WritableRoots {
		if !slices.Contains(roots, row) {
			roots = append(roots, row)
		}
	}
	return roots
}

// GuardPolicy builds the validated-input guard policy.
func (c *Config) GuardPolicy() policy.GuardPolicy {
	paths, _ := c.DenyPaths()
	download := c.DownloadDir()
	guard := policy.DefaultGuardPolicy()
	guard.Workspace = c.Workspace
	guard.ReadOnlyRoots = append([]string{}, c.ReadOnlyRoots...)
	guard.WritableRoots = c.AllWritableRoots()
	guard.DownloadDir = download
	guard.DenyPaths = paths
	c.Permissions.applyTo(&guard)
	if !slices.ContainsFunc(guard.ReadOnlyRoots, func(root string) bool { return policy.HasPathPrefix(c.StateDir, root) }) {
		guard.ReadOnlyRoots = append(guard.ReadOnlyRoots, c.StateDir)
	}
	if c.SandboxReadOnlyHome && c.Backend == "bubblewrap" {
		if home, ok := os.LookupEnv("HOME"); ok && !slices.Contains(guard.ReadOnlyRoots, home) {
			guard.ReadOnlyRoots = append(guard.ReadOnlyRoots, home)
		}
	}
	if c.Backend == "none" && !c.ReadOnlyHost {
		guard.OutsideRead = policy.GuardAllow
		guard.ProtectedRead = policy.GuardAllow
	}
	if c.ReadOnlyHost {
		patterns := []string{c.StateDir, c.StateDir + "/**"}
		if relative, err := filepath.Rel(c.Workspace, c.StateDir); err == nil && relative != "." &&
			!strings.HasPrefix(relative, "..") && !filepath.IsAbs(relative) {
			patterns = append(patterns, relative, relative+"/**")
		}
		seen := map[string]bool{}
		kept := guard.ProtectedPaths[:0]
		for _, path := range guard.ProtectedPaths {
			if !seen[path] {
				seen[path] = true
				kept = append(kept, path)
			}
		}
		guard.ProtectedPaths = kept
		for _, pattern := range patterns {
			if !seen[pattern] {
				seen[pattern] = true
				guard.ProtectedPaths = append(guard.ProtectedPaths, pattern)
			}
		}
	}
	return guard
}

// ReadOnlyHost reports the forced inspection posture.
func (c *Config) ReadOnlyHostFlag() bool { return c.ReadOnlyHost }

// ReadOnlyReasonText is the displayed inspection reason.
func (c *Config) ReadOnlyReasonText() string {
	if c.ReadOnlyReason == nil {
		return ""
	}
	return *c.ReadOnlyReason
}

// ForceReadOnlyHost forces the restricted inspection posture.
func (c *Config) ForceReadOnlyHost(reason string) {
	c.ReadOnlyHost = true
	c.ReadOnlyReason = &reason
	c.Backend = "none"
	c.ContainerImage = nil
	c.DelegationEnabled = false
	c.MaxSubagents = 1
	c.Mode = policy.ModePlan
	strict := policy.PermissionStrict
	c.PermissionMode = &strict
	c.ToolApprovals = false
	c.Tools = []string{"read", "inspect"}
	c.Modules = []string{}
	c.PostEditDiagnostics = map[string]DiagnosticServer{}
	c.BackgroundChecks = map[string]BackgroundCheck{}
	c.WebNetwork = false
	c.BrowserDownloads = false
	c.SandboxNetwork = false
	c.SandboxSSHAgent = false
	c.AutoResume = false
	c.DeferOptionalTools = false
	c.Permissions.OutsideRead = policy.GuardAllow
	c.Permissions.OutsideWrite = policy.GuardDeny
	c.Permissions.OutsideShell = policy.GuardDeny
	c.Permissions.BashDefault = policy.GuardDeny
	c.Permissions.BashAllow = []string{}
	c.Permissions.ProtectedRead = policy.GuardDeny
	c.Permissions.ProtectedWrite = policy.GuardDeny
	protected := append([]string{}, policy.DefaultGuardPolicy().ProtectedPaths...)
	protected = append(protected, hostInspectionProtectedPaths...)
	seen := map[string]bool{}
	deduped := protected[:0]
	for _, pattern := range protected {
		if !seen[pattern] {
			seen[pattern] = true
			deduped = append(deduped, pattern)
		}
	}
	c.Permissions.ProtectedPaths = deduped
}

// ApplyPermissionMode resolves the launch permission preset onto mode and approvals.
func (c *Config) ApplyPermissionMode() {
	if c.PermissionMode == nil {
		return
	}
	switch *c.PermissionMode {
	case policy.PermissionStrict:
		c.Mode = policy.PermissionStrict.Mode()
		c.ToolApprovals = false
	case policy.PermissionGuarded, policy.PermissionPermissive:
		c.Mode = policy.ModeExec
	case policy.PermissionYolo:
		c.Mode = policy.ModeExec
		c.ToolApprovals = false
	}
}

// LaunchApprovalPolicy is the approval policy selected for this launch.
func (c *Config) LaunchApprovalPolicy() (policy.ApprovalMode, bool) {
	if c.ApprovalPolicy != nil {
		return *c.ApprovalPolicy, true
	}
	if c.PermissionMode == nil {
		return "", false
	}
	switch *c.PermissionMode {
	case policy.PermissionStrict:
		return policy.ApprovalStrict, true
	case policy.PermissionGuarded:
		return policy.ApprovalLax, true
	case policy.PermissionPermissive, policy.PermissionYolo:
		return policy.ApprovalOff, true
	}
	return "", false
}

// Validate checks every configuration constraint.
func (c *Config) Validate() error {
	if err := c.APIProxy.Validate(); err != nil {
		return err
	}
	if err := validateInstructionFiles(c.InstructionFiles); err != nil {
		return err
	}
	if err := ValidateResources(c.Resources); err != nil {
		return err
	}
	if err := ValidateRoles(c); err != nil {
		return err
	}
	if err := c.validateShell(); err != nil {
		return err
	}
	if err := c.validateEndpoints(); err != nil {
		return err
	}
	if err := c.validateRoutes(); err != nil {
		return err
	}
	if err := c.validateLimits(); err != nil {
		return err
	}
	if err := c.validateSandboxLimits(); err != nil {
		return err
	}
	if err := c.validateChecks(); err != nil {
		return err
	}
	if err := c.validateDelegation(); err != nil {
		return err
	}
	if err := c.validateBackend(); err != nil {
		return err
	}
	if err := c.validateTools(); err != nil {
		return err
	}
	if err := c.Git.ValidateGitIdentity(); err != nil {
		return err
	}
	return c.validateIdentity()
}

func validateInstructionFiles(files []string) error {
	if len(files) > 8 {
		return errors.New("at most eight instruction files can be selected")
	}
	seen := map[string]bool{}
	for _, file := range files {
		if file == "" || len(file) > 256 || !validNormalPath(file) || seen[file] {
			return errors.New("instruction files require unique bounded relative paths")
		}
		seen[file] = true
	}
	return nil
}

func validApplicationName(name string, max int) bool {
	if name == "" || len(name) > max {
		return false
	}
	for _, b := range []byte(name) {
		if !isASCIIAlnum(b) && b != '_' && b != '-' {
			return false
		}
	}
	return true
}

func validResourceDescription(description string) bool {
	if description == "" || len(description) > 256 {
		return false
	}
	for _, r := range description {
		if r < 0x20 || r == 0x7f {
			return false
		}
	}
	return true
}

// ValidateResources checks resource catalog metadata.
func ValidateResources(entries []ResourceEntry) error {
	if len(entries) > 32 {
		return errors.New("resource catalog exceeds 32 entries")
	}
	roots := 0
	names := map[string]bool{}
	for _, entry := range entries {
		if entry.Kind == ResourceSkillRoot {
			roots++
			if roots > 8 {
				return errors.New("resource catalog exceeds 8 skill roots")
			}
		}
		validKind := entry.Kind == ResourceSkill || entry.Kind == ResourcePrompt ||
			entry.Kind == ResourceReference || entry.Kind == ResourceSkillRoot
		if entry.Name == "" || len(entry.Name) > 64 || !validApplicationName(entry.Name, 64) ||
			!slices.Contains([]string{"skill", "prompt", "resource", "skill_root"}, string(entry.Kind)) ||
			!validKind || names[entry.Name] || !validResourceDescription(entry.Description) ||
			entry.Path == "" || len(entry.Path) > 256 || !validNormalPath(entry.Path) {
			return errors.New("invalid or duplicate resource metadata")
		}
		names[entry.Name] = true
	}
	return nil
}

func (c *Config) validateShell() error {
	if len(c.ShellEnvironment) > MaxShellEnvironmentEntries {
		return fmt.Errorf("shell environment must have at most %d entries", MaxShellEnvironmentEntries)
	}
	for key := range c.ShellEnvironment {
		if key == "" {
			return errors.New("shell environment keys must not be empty")
		}
	}
	if err := sandbox.ValidateShellEnvironment(c.ShellEnvironment); err != nil {
		return fmt.Errorf("invalid shell environment: %w", err)
	}
	if c.ShellHome != nil {
		if err := validateShellHome(*c.ShellHome); err != nil {
			return err
		}
	}
	return nil
}

func (c *Config) validateEndpoints() error {
	for name, url := range c.Endpoints {
		if !protocol.ValidEndpointName(name) {
			return errors.New("endpoint names use 1 to 32 lowercase letters, digits, - or _")
		}
		kind := models.Kind(protocol.EndpointPrefix + name)
		if _, err := models.NewHTTPProvider(kind, "validation", models.NewSecret(""), url, ""); err != nil {
			return fmt.Errorf("invalid endpoint %s: %w", name, err)
		}
	}
	return nil
}

func (c *Config) validateRoutes() error {
	if c.PermissionMode != nil {
		if _, err := policy.NewGuard(c.GuardPolicy()); err != nil {
			return err
		}
	}
	if c.PinnedModel != nil {
		if err := c.PinnedModel.ValidateRoleRoute(); err != nil {
			return err
		}
	}
	if c.Fallback != nil {
		if err := c.Fallback.ValidateRoleRoute(); err != nil {
			return err
		}
	}
	if c.DefaultModels != nil {
		for _, route := range c.DefaultModels.Routes() {
			if err := route.Route.Validate(c); err != nil {
				return err
			}
		}
	}
	if (c.DefaultModels == nil || c.DefaultModelOverride) && c.ReasoningEffort != nil {
		if c.Script != nil {
			return errors.New("scripted providers do not support reasoning effort")
		}
		kind := models.Codex
		if c.Provider != nil {
			kind = *c.Provider
		}
		endpoint := ""
		if c.Endpoint != nil {
			endpoint = *c.Endpoint
		}
		provider, err := models.NewHTTPProvider(kind, c.ModelID(), models.NewSecret(""), endpoint, "capability-check")
		if err != nil {
			return err
		}
		if kind == models.OpenCode || kind == models.OpenCodeGo {
			provider.SetReasoningPlan(reasoningPlan(kind, c.StateDir, c.ModelID()))
		} else if _, compatible := kind.Endpoint(); compatible {
			provider.SetReasoningPlan(CompatibleReasoningPlan(kind, c.StateDir, c.Endpoint, c.ModelID()))
		}
		if err := provider.SetReasoning(c.ReasoningEffort); err != nil {
			return err
		}
	}
	return nil
}

func (c *Config) validateLimits() error {
	if len(c.DeferredTools) > 32 {
		return errors.New("invalid deferred tool selection")
	}
	for _, name := range c.DeferredTools {
		if name == "" || len(name) > 128 || name == "discover_tools" || name == "discover_resources" {
			return errors.New("invalid deferred tool selection")
		}
	}
	if c.CompactReserveTokens > MaxCompactReserveTokens {
		return errors.New("compaction reserve must be between 0 and 1000000 tokens")
	}
	if c.CompactThresholdPct < MinThresholdPercent || c.CompactThresholdPct > MaxThresholdPercent {
		return errors.New("compaction threshold percent must be between 1 and 100")
	}
	if c.CompactKeepRecent > MaxCompactAfterTokens {
		return errors.New("recent context budget must be between 0 and 1000000 tokens")
	}
	if c.CompactSummaryTokens > MaxSummaryTokens {
		return errors.New("summary output budget must be between 0 and 32768 tokens")
	}
	if c.CompactAfterTokens > MaxCompactAfterTokens {
		return errors.New("compaction absolute threshold must be between 0 and 1000000 tokens")
	}
	if c.ContextPrune.MaxChars < MinPruneChars || c.ContextPrune.MaxChars > MaxPruneChars {
		return errors.New("context prune character limit must be between 256 and 16384")
	}
	if c.StaleToolChars != nil && (*c.StaleToolChars < MinPruneChars || *c.StaleToolChars > MaxPruneChars) {
		return errors.New("stale tool character limit must be between 256 and 16384")
	}
	if c.ProviderRetries > 2 {
		return errors.New("provider retries must be between 0 and 2")
	}
	return nil
}

func (c *Config) validateSandboxLimits() error {
	if err := sandbox.ValidateScratchLimit(c.SandboxScratchMB); err != nil {
		return fmt.Errorf("invalid sandbox limit: %w", err)
	}
	limits := sandbox.LimitsFromSettings(c.SandboxCPUCores, c.SandboxMemoryMB)
	if err := limits.Validate(); err != nil {
		return fmt.Errorf("invalid sandbox limit: %w", err)
	}
	if _, err := c.CPUSelection(); err != nil {
		return fmt.Errorf("invalid sandbox limit: %w", err)
	}
	return nil
}

// CPUSelection picks the session CPUs. A nil result means no limit.
func (c *Config) CPUSelection() ([]uint16, error) {
	allowed, err := sandbox.AllowedCPUs()
	if err != nil {
		return nil, fmt.Errorf("cannot read the allowed CPUs: %w", err)
	}
	var previous []uint16
	if state, ok := sandbox.SessionCPUState(); ok {
		previous = state.Applied
	}
	return sandbox.SelectCPUs(c.SandboxCPUMap, c.SandboxCPUCores, c.SandboxCPUList, allowed, previous)
}

func (c *Config) validateChecks() error {
	hasAll := func(names ...string) bool {
		for _, name := range names {
			if !slices.Contains(c.Tools, name) {
				return false
			}
		}
		return true
	}
	if len(c.BackgroundChecks) > 8 ||
		(len(c.BackgroundChecks) > 0 && !hasAll("checks", "jobs", "bash")) ||
		(slices.Contains(c.Tools, "checks") && !hasAll("jobs", "bash")) {
		return errors.New("background checks require enabled checks, jobs, bash and at most eight configurations")
	}
	for name, check := range c.BackgroundChecks {
		if !validBackgroundCheck(name, check) {
			return errors.New("invalid bounded background-check configuration")
		}
	}
	if len(c.PostEditDiagnostics) > 32 ||
		(len(c.PostEditDiagnostics) > 0 && !slices.Contains(c.Tools, "lsp")) {
		return errors.New("post-edit diagnostics require enabled LSP and at most 32 extension mappings")
	}
	for extension, server := range c.PostEditDiagnostics {
		if !validDiagnosticMapping(extension, server) {
			return errors.New("invalid post-edit diagnostic mapping")
		}
	}
	return nil
}

func validBackgroundCheck(name string, check BackgroundCheck) bool {
	if name == "" || len(name) > 12 {
		return false
	}
	for _, b := range []byte(name) {
		if !isASCIIAlnum(b) && b != '-' {
			return false
		}
	}
	if len(check.Inputs) == 0 || len(check.Inputs) > 32 ||
		check.TimeoutMS < 1 || check.TimeoutMS > 110_000 ||
		check.Command == "" || len(check.Command) > 128 ||
		check.Configuration == "" || len(check.Configuration) > 1024 ||
		!validNormalPath(check.Configuration) {
		return false
	}
	for _, input := range check.Inputs {
		if input == "" || len(input) > 1024 || !validNormalPath(input) {
			return false
		}
	}
	return true
}

func validDiagnosticMapping(extension string, server DiagnosticServer) bool {
	if extension == "" || len(extension) > 16 {
		return false
	}
	for _, b := range []byte(extension) {
		if !isASCIIAlnum(b) {
			return false
		}
	}
	return server.Server != "" && len(server.Server) <= 128 &&
		server.Language != "" && len(server.Language) <= 128 &&
		server.Configuration != "" && len(server.Configuration) <= 1024 &&
		validNormalPath(server.Configuration)
}

func (c *Config) validateDelegation() error {
	if c.MaxSubagents == 0 || c.MaxSubagents > MaxSubagentsLimit {
		return errors.New("max_subagents must be 1 through 8")
	}
	if len(c.ProjectTrust) > 64 {
		return errors.New("too many project trust approvals")
	}
	identities := map[string]bool{}
	for _, approval := range c.ProjectTrust {
		if err := approval.Validate(); err != nil {
			return err
		}
		key := approval.ProjectRoot + "\x00" + approval.Configuration
		if identities[key] {
			return errors.New("duplicate project trust approval")
		}
		identities[key] = true
	}
	return nil
}

func (c *Config) validateBackend() error {
	if c.Backend == "docker" || c.Backend == "podman" {
		if c.ContainerImage == nil {
			return errors.New("container backends require an explicit local container_image")
		}
		if err := sandbox.ValidateContainerRuntime(c.Backend, *c.ContainerImage); err != nil {
			return err
		}
	}
	if c.Backend != "none" && c.Backend != "bubblewrap" && c.Backend != "docker" && c.Backend != "podman" {
		return errors.New("backend is unavailable; no fallback will be selected")
	}
	if err := c.Quota.Validate(); err != nil {
		return err
	}
	capabilities := sandbox.QuotaCapabilities{AggregateProcesses: true}
	if c.Backend == "docker" || c.Backend == "podman" {
		capabilities.Memory = true
		capabilities.CPU = true
		capabilities.Tmp = true
	}
	if _, err := sandbox.NewQuotaReport(c.Quota, c.Backend, capabilities); err != nil {
		return err
	}
	if c.SandboxScanLimit < 1 || c.SandboxScanLimit > sandbox.MaxScanLimit {
		return errors.New("sandbox scan limit must be between 1 and 1000000")
	}
	return nil
}

func (c *Config) validateTools() error {
	allowed := []string{
		"read", "inspect", "write", "edit", "bash", "search", "ast_search", "lsp",
		"debugger", "browser_use", "computer_use", "code_worker", "delegate", "jobs", "service", "checks",
		"ask_user_question", "todo", "discover_resources", "discover_tools", "mcp",
		"web_search", "resources",
	}
	seen := map[string]bool{}
	for _, tool := range c.Tools {
		mcpCall := false
		if name, ok := strings.CutPrefix(tool, "mcp__"); ok && len(name) <= 130 {
			if server, toolName, found := strings.Cut(name, "__"); found &&
				server != "" && len(server) <= 64 && len(toolName) <= 64 &&
				!strings.Contains(server, "__") && !strings.Contains(toolName, "__") &&
				toolName != "" {
				serverOK := true
				for _, b := range []byte(server) {
					if !isASCIIAlnum(b) && b != '_' {
						serverOK = false
					}
				}
				toolOK := true
				for _, b := range []byte(toolName) {
					if !isASCIIAlnum(b) && b != '_' && b != '-' {
						toolOK = false
					}
				}
				mcpCall = serverOK && toolOK
			}
		}
		if (!slices.Contains(allowed, tool) && !mcpCall) || seen[tool] {
			return errors.New("unknown or duplicate built-in tool")
		}
		seen[tool] = true
	}
	if !slices.Contains(c.Tools, "bash") {
		if slices.Contains(c.Tools, "jobs") {
			return errors.New("managed jobs require enabled bash")
		}
		if slices.Contains(c.Tools, "service") {
			return errors.New("managed services require enabled bash")
		}
	}
	return nil
}

func (c *Config) validateIdentity() error {
	if c.Model != nil && (*c.Model == "" || len(*c.Model) > 256) {
		return errors.New("invalid model identifier")
	}
	if len(c.Modules) > 32 || len(c.ReadOnlyRoots) > 32 || len(c.WritableRoots) > 32 {
		return errors.New("too many modules, read-only roots, or writable roots")
	}
	return c.validateWritableRoots()
}

func resolveWritableRoot(root string) (string, error) {
	if !filepath.IsAbs(root) {
		return "", fmt.Errorf("writable root must be absolute: %s", root)
	}
	if slices.Contains(strings.Split(root, "/"), "..") {
		return "", fmt.Errorf("writable root cannot contain parent traversal: %s", root)
	}
	refused := func(path string) bool {
		clean := filepath.Clean(path)
		for _, dangerous := range DangerousWritableRoots {
			if clean == filepath.Clean(dangerous) {
				return true
			}
		}
		return false
	}
	if refused(root) {
		return "", fmt.Errorf("writable root is refused: %s", root)
	}
	resolved, err := filepath.EvalSymlinks(root)
	if err != nil {
		return "", fmt.Errorf("writable root does not exist: %s", root)
	}
	info, err := os.Stat(resolved)
	if err != nil || !info.IsDir() {
		return "", fmt.Errorf("writable root must be a directory: %s", root)
	}
	if refused(resolved) {
		return "", fmt.Errorf("writable root is refused: %s", resolved)
	}
	return resolved, nil
}

func (c *Config) holdsCredentials(resolved string, home string, hasHome bool) bool {
	for _, base := range []string{c.StateDir, DefaultDir()} {
		if policy.HasPathPrefix(base, resolved) || base == resolved {
			return true
		}
	}
	if hasHome {
		for _, relative := range []string{".spore", ".ssh", ".aws", ".gnupg"} {
			if filepath.Clean(resolved) == filepath.Clean(filepath.Join(home, relative)) {
				return true
			}
		}
	}
	return false
}

func (c *Config) validateWritableRoots() error {
	home, hasHome := os.LookupEnv("HOME")
	for _, root := range c.WritableRoots {
		resolved, err := resolveWritableRoot(root)
		if err != nil {
			return err
		}
		if c.holdsCredentials(resolved, home, hasHome) || filepath.Clean(resolved) == "/" ||
			(hasHome && filepath.Clean(resolved) == filepath.Clean(home)) {
			return fmt.Errorf("writable root exposes credentials or the whole home: %s", resolved)
		}
	}
	return nil
}

func validNormalPath(path string) bool {
	if path == "" || strings.HasPrefix(path, "/") {
		return false
	}
	parts := strings.Split(path, "/")
	if parts[0] == "." {
		return false
	}
	normal := false
	for _, part := range parts {
		if part == ".." {
			return false
		}
		if part != "" && part != "." {
			normal = true
		}
	}
	return normal
}

func validateShellHome(home string) error {
	if !filepath.IsAbs(home) {
		return errors.New("shell home must be an absolute path")
	}
	if len(home) > MaxShellHomeLength {
		return fmt.Errorf("shell home must be at most %d bytes", MaxShellHomeLength)
	}
	if strings.ContainsRune(home, 0) {
		return errors.New("shell home must not contain NUL")
	}
	info, err := os.Lstat(home)
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			return nil
		}
		return fmt.Errorf("cannot inspect shell home: %w", rustIOError(err))
	}
	if info.Mode()&fs.ModeSymlink != 0 {
		return errors.New("shell home must not be a symlink")
	}
	if !info.IsDir() {
		return errors.New("shell home must be a directory")
	}
	return nil
}

func prepareShellHome(path string) error {
	info, err := os.Lstat(path)
	switch {
	case err == nil:
		if info.Mode()&fs.ModeSymlink != 0 {
			return errors.New("shell home must not be a symlink")
		}
		if !info.IsDir() {
			return errors.New("shell home must be a directory")
		}
		return nil
	case errors.Is(err, fs.ErrNotExist):
		return os.MkdirAll(path, 0o700)
	default:
		return err
	}
}

// PrepareState canonicalizes paths, creates the state layout and seeds config.
func (c *Config) PrepareState() error {
	canonical := func(path string) (string, error) {
		absolute, err := filepath.Abs(path)
		if err != nil {
			return "", err
		}
		resolved, err := filepath.EvalSymlinks(absolute)
		if err != nil {
			return "", err
		}
		return resolved, nil
	}
	workspace, err := canonical(c.Workspace)
	if err != nil {
		return rustIOError(err)
	}
	c.Workspace = workspace
	readOnly := make([]string, 0, len(c.ReadOnlyRoots))
	for _, root := range c.ReadOnlyRoots {
		resolved, err := canonical(root)
		if err != nil {
			return rustIOError(err)
		}
		readOnly = append(readOnly, resolved)
	}
	c.ReadOnlyRoots = readOnly
	writable := make([]string, 0, len(c.WritableRoots))
	for _, root := range c.WritableRoots {
		resolved, err := canonical(root)
		if err != nil {
			return rustIOError(err)
		}
		writable = append(writable, resolved)
	}
	c.WritableRoots = writable
	absolute := c.StateDir
	if !filepath.IsAbs(absolute) {
		cwd, err := os.Getwd()
		if err != nil {
			return err
		}
		absolute = cwd + string(os.PathSeparator) + absolute
	}
	if slices.Contains(strings.Split(absolute, "/"), "..") {
		return errors.New("state path cannot contain parent traversal")
	}
	ancestor := absolute
	var missing []string
	for {
		if _, err := os.Stat(ancestor); err == nil {
			break
		}
		base := filepath.Base(ancestor)
		if base == "." || base == "/" || base == "" {
			return errors.New("invalid state path")
		}
		missing = append(missing, base)
		parent := filepath.Dir(ancestor)
		if parent == ancestor {
			return errors.New("invalid state parent")
		}
		ancestor = parent
	}
	resolved, err := filepath.EvalSymlinks(ancestor)
	if err != nil {
		return rustIOError(err)
	}
	for i := len(missing) - 1; i >= 0; i-- {
		resolved = filepath.Join(resolved, missing[i])
	}
	if c.Backend != "none" && !c.ReadOnlyHost {
		roots := append([]string{c.Workspace}, c.ReadOnlyRoots...)
		roots = append(roots, c.WritableRoots...)
		for _, root := range roots {
			if policy.HasPathPrefix(resolved, root) {
				return errors.New("state and credentials cannot be inside mounted project roots")
			}
		}
	}
	if err := EnsureLayout(resolved); err != nil {
		return err
	}
	c.StateDir = resolved
	shared, err := LoadSharedEnvironment(c.StateDir)
	if err != nil {
		return err
	}
	if shared == nil {
		shared = map[string]string{}
	}
	c.SharedEnvironment = shared
	folder := c.DownloadDir()
	if err := PrepareDownloadDir(folder); err != nil {
		return fmt.Errorf("download folder %s was not created: %w", folder, err)
	}
	_, _ = PruneDownloads(folder)
	if c.ShellHome != nil || c.Backend != "none" || c.CleanEnvironment {
		home := ""
		if c.ShellHome != nil {
			home = *c.ShellHome
		} else {
			home = ShellDir(c.StateDir)
		}
		if err := prepareShellHome(home); err != nil {
			return err
		}
		c.ShellHome = &home
	}
	path := ConfigPath(c.StateDir)
	if _, err := os.Lstat(path); err == nil {
		return nil
	} else if !errors.Is(err, fs.ErrNotExist) {
		return rustIOError(err)
	}
	if err := c.SaveYAML(path); err != nil {
		return err
	}
	return nil
}

// ValidUTF8 is used by configuration helpers.
func ValidUTF8(text string) bool { return utf8.ValidString(text) }
