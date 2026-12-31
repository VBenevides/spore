package tui

import (
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/protocol"
)

// The settings window holds local drafts. Secrets never enter this state.

var settingsTabs = []string{"General", "Auth & Models", "AI Capabilities", "Sandbox", "API Proxy", "Extensions", "Experimental"}

const (
	tabInterface = iota
	tabAuth
	tabCapabilities
	tabSandbox
	tabAPIProxy
	tabExtensions
	tabExperimental
)

const (
	storageSection = "Storage"
	searchLimit    = 128
)

var extensionKeys = []string{"extensions.typst", "extensions.ouro", "extensions.browser"}
var extensionTitles = []string{"Typst", "Ouro", "Browser"}

type settingsEffectKind int

const (
	effectNone settingsEffectKind = iota
	effectClose
	effectApply
	effectInstall
	effectModels
	effectGoals
	effectPermissions
	effectLogin
	effectAccounts
	effectAddEndpoint
	effectUsage
	effectYolo
	effectProxy
)

// settingsEffect is work that the window asks the client to do.
type settingsEffect struct {
	kind   settingsEffectKind
	name   string
	enable bool
	update protocol.SettingsUpdate
}

type choiceMenu struct {
	key, title string
	current    int
	selected   int
	choices    []jsontext.Value
	filter     string
}

type checkMenu struct {
	key, title string
	selected   int
	choices    []jsontext.Value
	checked    []bool
	filter     string
	// note explains a dependency change.
	note string
}

// hit is a click target of the last frame.
type hit struct {
	index int
	rect  Rect
}

type settingsWindow struct {
	// unloaded marks a window that waits for its first snapshot request.
	unloaded     bool
	snapshot     *protocol.SettingsSnapshot
	group        int
	section      int
	selected     int
	sectionFocus bool
	details      bool
	detailScroll int
	expanded     map[string]bool
	column       int
	exitChoice   int
	drafts       map[string]jsontext.Value
	searching    bool
	search       Editor
	menu         *choiceMenu
	checks       *checkMenu
	suggestions  []string
	suggestion   int
	editKey      string
	editor       *Editor
	discard      bool
	confirmKey   string
	confirmValue jsontext.Value
	confirmText  string
	confirmYes   bool // the marked answer of the risk popup
	saving       bool
	retried      bool
	message      string
	// install is the running step of an extension installation.
	install installStatus
	// context resolves a launch value that the client knows better.
	yolo *bool

	usage          []usageRow
	usageLoaded    bool
	usageRequested bool
	usageOpen      int

	// openTab and openSection apply when the first snapshot arrives.
	openTab     int
	openSection string

	tabHits, railHits, fieldHits, checkHits, choiceHits []hit
}

func newSettingsWindow(tab int, section string) *settingsWindow {
	return &settingsWindow{openTab: tab, openSection: section, drafts: map[string]jsontext.Value{}, expanded: map[string]bool{}, usageOpen: -1}
}

func jsonOf(value any) jsontext.Value {
	raw, err := json.Marshal(value)
	if err != nil {
		return jsontext.Value("null")
	}
	return raw
}

func sameValue(x, y jsontext.Value) bool {
	canonical := func(v jsontext.Value) string {
		if len(v) == 0 {
			return "null"
		}
		c := v.Clone()
		if c.Canonicalize() != nil {
			return string(v)
		}
		return string(c)
	}
	return canonical(x) == canonical(y)
}

func isNull(value jsontext.Value) bool { return len(value) == 0 || value.Kind() == 'n' }

func savedValue(entry *protocol.Setting) jsontext.Value {
	if !isNull(entry.Saved) {
		return entry.Saved
	}
	return entry.Value
}

func (w *settingsWindow) entry(key string) *protocol.Setting {
	if w.snapshot == nil {
		return nil
	}
	for index := range w.snapshot.Entries {
		if w.snapshot.Entries[index].Key == key {
			return &w.snapshot.Entries[index]
		}
	}
	return nil
}

// load replaces the snapshot and drops the drafts. The quota object becomes one
// row for each limit.
func (w *settingsWindow) load(snapshot protocol.SettingsSnapshot) {
	w.snapshot = &snapshot
	if quota := w.entry("quota"); quota != nil {
		template := *quota
		backend := "configured"
		if entry := w.entry("backend"); entry != nil && stringValue(entry.Value) != "" {
			backend = stringValue(entry.Value)
		}
		field := func(raw jsontext.Value, name string) jsontext.Value {
			object, _ := snapshotObject(raw)
			if value := object[name]; value != nil {
				return value
			}
			return jsontext.Value("null")
		}
		for index, name := range protocol.QuotaFields {
			entry := template
			entry.Key, entry.Kind = "quota."+name, "quota-number"
			entry.Value, entry.Saved = field(template.Value, name), field(template.Saved, name)
			entry.Default = field(template.Default, name)
			entry.Order, entry.MaxLength, entry.Choices = template.Order+uint32(index), 20, nil
			scope := "Bounds each operation on docker and podman only."
			if name == "max_processes" {
				scope = "Counts concurrent operations on every backend."
			}
			entry.Description = "Tool-execution resource limit for the " + backend + " backend, not a model or provider quota. " + scope + " Clear the value to remove this limit."
			w.snapshot.Entries = append(w.snapshot.Entries, entry)
		}
	}
	w.drafts = map[string]jsontext.Value{}
	w.syncQuota()
	w.confirmKey, w.saving = "", false
	if w.message == "" {
		w.message = "Loaded. Startup defaults do not change the current model or active sandbox."
	}
}

// syncQuota locks the limits that the backend cannot enforce. A row that holds
// a value stays editable, so the user can clear it.
func (w *settingsWindow) syncQuota() {
	entry := w.entry("backend")
	if entry == nil {
		return
	}
	backend := stringValue(w.valueOf(entry))
	if backend == "" {
		return
	}
	enforced := backend == "docker" || backend == "podman"
	for index := range w.snapshot.Entries {
		row := &w.snapshot.Entries[index]
		if !strings.HasPrefix(row.Key, "quota.") || row.Key == "quota.max_processes" {
			continue
		}
		row.Restriction = nil
		if !enforced && isNull(savedValue(row)) {
			text := "The " + backend + " backend cannot enforce this limit. It needs docker or podman."
			row.Restriction = &text
		}
	}
}

func (w *settingsWindow) valueOf(entry *protocol.Setting) jsontext.Value {
	if draft, ok := w.drafts[entry.Key]; ok {
		return draft
	}
	return savedValue(entry)
}

// effective replaces an interface value of the wrong type with its default.
func (w *settingsWindow) effective(entry *protocol.Setting) jsontext.Value {
	value := w.valueOf(entry)
	if _, drafted := w.drafts[entry.Key]; drafted || !isNull(entry.Saved) || !strings.HasPrefix(entry.Key, "interface.") {
		return value
	}
	compatible := true
	switch kindOf(entry) {
	case "boolean":
		compatible = value.Kind() == 't' || value.Kind() == 'f'
	case "enum", "text":
		compatible = value.Kind() == '"'
	case "list":
		compatible = value.Kind() == '['
	case "number":
		compatible = value.Kind() == '0'
	}
	if compatible {
		return value
	}
	return protocol.DefaultValue(entry.Key)
}

func kindOf(entry *protocol.Setting) string {
	if strings.HasPrefix(entry.Key, "interface.") {
		return protocol.Kind(entry.Key)
	}
	return entry.Kind
}

func (w *settingsWindow) kindOfKey(key string) string {
	if strings.HasPrefix(key, "interface.") {
		return protocol.Kind(key)
	}
	if entry := w.entry(key); entry != nil {
		return entry.Kind
	}
	return "text"
}

func (w *settingsWindow) changed(entry *protocol.Setting) bool {
	draft, ok := w.drafts[entry.Key]
	return ok && !sameValue(draft, savedValue(entry))
}

func choicesOf(entry *protocol.Setting) []jsontext.Value {
	switch {
	case entry.Key == "tools":
		choices := slices.Clone(entry.Choices)
		order := []string{"read", "write", "edit", "bash", "search", "jobs", "service", "discover_resources"}
		rank := func(choice jsontext.Value) int {
			if index := slices.Index(order, stringValue(choice)); index >= 0 {
				return index
			}
			return len(order)
		}
		slices.SortStableFunc(choices, func(x, y jsontext.Value) int { return rank(x) - rank(y) })
		return choices
	case entry.Key == "git.name" || entry.Key == "git.email":
		return []jsontext.Value{jsontext.Value("null"), jsontext.Value(`""`), jsontext.Value(`"Custom"`)}
	case entry.Key == "compact_after_tokens":
		return []jsontext.Value{jsontext.Value("0"), jsontext.Value("64000"), jsontext.Value("128000"), jsontext.Value("256000"), jsontext.Value("512000"), jsontext.Value(`"Custom"`)}
	case len(entry.Choices) == 0 && strings.HasPrefix(entry.Key, "interface."):
		return protocol.Choices(entry.Key)
	}
	return entry.Choices
}

func settingValueLabel(key string, value jsontext.Value) string {
	if choice := stringValue(value); value.Kind() == '"' && slices.Contains(protocol.RoleKeys, key) {
		sources := protocol.RoleSources(key)
		if !slices.Contains(sources, choice) || choice == "" {
			return choice
		}
		label := strings.ToUpper(choice[:1]) + choice[1:]
		if choice == sources[0] {
			label += " (Default)"
		}
		return label
	}
	if key == "git.name" || key == "git.email" {
		if isNull(value) {
			return "Inherit (Default)"
		}
		if value.Kind() == '"' && stringValue(value) == "" {
			return "Empty"
		}
	}
	if key == "compact_after_tokens" && value.Kind() == '0' {
		switch tokens := snapshotUint(value); {
		case tokens == 0:
			return "Disabled (0)"
		case tokens%1000 == 0:
			return fmt.Sprintf("%dk", tokens/1000)
		default:
			return strconv.FormatUint(tokens, 10)
		}
	}
	return protocol.DisplayValue(value)
}

func settingLabel(key string) string {
	if rest, ok := strings.CutPrefix(key, "skills."); ok {
		if dot := strings.LastIndexByte(rest, '.'); dot >= 0 {
			field := map[string]string{"enabled": "Active", "invocation": "Current invocation", "user_visible": "User visible"}[rest[dot+1:]]
			return rest[:dot] + " — " + firstOf(field, "Visible to agent")
		}
	}
	switch key {
	case "quota.max_processes":
		return "Max concurrent processes"
	case "quota.memory_bytes":
		return "Memory limit (bytes)"
	case "quota.cpu_millis":
		return "CPU limit (millicores)"
	case "quota.tmp_bytes":
		return "Temporary storage limit (bytes)"
	}
	return protocol.Title(key)
}

func settingSection(key string) string {
	has := func(prefix string) bool { return strings.HasPrefix(key, prefix) }
	is := func(names ...string) bool { return slices.Contains(names, key) }
	switch {
	case is("agent_backend"):
		return "General"
	case has("agent_components."):
		return "Agent components"
	case is("pinned_model") || slices.Contains(protocol.DefaultModelKeys, key):
		return "Default Models"
	case slices.Contains(protocol.StorageKeys, key):
		return storageSection
	case has("interface.") || is("adhd"):
		return "Interface"
	case has("git."):
		return "Git"
	case has("api_proxy."):
		return "API Proxy"
	case has("extensions."):
		return "Extensions"
	case has("auth."):
		return "Providers"
	case has("skills."):
		return "Skills"
	case has("compact_"):
		return "Compaction"
	case is("workspace", "state_dir"):
		return "Workspace"
	case is("auto_resume", "profile"):
		return "Startup"
	case is("provider", "model"):
		return "Model"
	case has("roles."):
		return "Roles"
	case is("fallback", "roles", "endpoint", "provider_retries", "provider_rotation", "auto_continue_on_quota", "reasoning_effort"):
		return "Routing"
	case is("tools", "modules", "defer_optional_tools", "web_network", "browser_downloads", "mode", "permission_mode", "approval_policy"):
		return "Tools"
	case is("reasoning_trace", "context_prune", "stale_tool_chars", "instruction_files", "deferred_tools", "resources", "resource_loading_enabled") || has("context_prune."):
		return "Context"
	case is("delegation_enabled", "max_subagents", "prewalk", "prewalk_into", "advisor", "project_trust", "post_edit_diagnostics", "background_checks", "script", "job_budget_ms"):
		return "Automation"
	case is("sandbox_cpu_map", "sandbox_cpu_cores", "sandbox_cpu_list", "sandbox_memory_mb", "sandbox_scratch_mb"):
		return "Command limits"
	case is("credentials_aws", "credentials_gcloud", "credentials_kubernetes"):
		return "Credentials"
	case has("permissions."):
		return "File Permissions"
	case has("guard."):
		return "Guard actions"
	case is("goals.manage"):
		return "Goal templates"
	case is("yolo"):
		return "Session"
	case is("backend", "container_image", "sandbox_network", "sandbox_ssh_agent", "sandbox_read_only_home", "read_only_roots", "writable_roots"):
		return "Isolation"
	case is("sandbox_scan_limit"):
		return "Tool limits"
	case is("clean_environment", "shell_environment", "shell_home"):
		return "Shell"
	case is("quota") || has("quota."):
		return "Tool execution limits"
	}
	return "Other"
}

// groupTab maps a protocol group onto a tab. Interface joins General and
// Compaction joins AI Capabilities.
func groupTab(group string) (int, bool) {
	tab, ok := map[string]int{
		"General": tabInterface, "Interface": tabInterface, "Auth & Models": tabAuth,
		"AI Capabilities": tabCapabilities, "Compaction": tabCapabilities, "Sandbox": tabSandbox,
		"API Proxy": tabAPIProxy, "Extensions": tabExtensions, "Experimental": tabExperimental,
	}[group]
	return tab, ok
}

func storageTab() int {
	tab, _ := groupTab(protocol.Group(protocol.StorageKeys[0]))
	return tab
}

func tabOf(entry *protocol.Setting) int {
	if strings.HasPrefix(entry.Key, "interface.") {
		return tabInterface
	}
	if tab, ok := groupTab(entry.Group); ok {
		return tab
	}
	tab, _ := groupTab(protocol.Group(entry.Key))
	return tab
}

// fuzzyScore ranks a contiguous match above a subsequence.
func fuzzyScore(haystack, query string) (int, bool) {
	needle, hay := []rune(strings.ToLower(query)), []rune(strings.ToLower(haystack))
	if len(needle) == 0 {
		return 0, true
	}
	for start := 0; start+len(needle) <= len(hay); start++ {
		if slices.Equal(hay[start:start+len(needle)], needle) {
			return 2000 + len(needle)*10 - start, true
		}
	}
	cursor, last, score, run := 0, -1, 0, 0
	for _, wanted := range needle {
		offset := slices.Index(hay[cursor:], wanted)
		if offset < 0 {
			return 0, false
		}
		found := cursor + offset
		switch {
		case last < 0:
			score += 2
		case found == last+1:
			run++
			score += 10 + min(run, 8)*2
		default:
			run = 0
			score++
		}
		last, cursor = found, found+1
	}
	return score - min(len(hay)/40, 20), true
}

// entryScore needs every word of the query to match a visible field.
func entryScore(entry *protocol.Setting, value jsontext.Value, query string) (int, bool) {
	fields := []struct {
		text   string
		weight int
	}{{entry.Key, 400}, {protocol.Title(entry.Key), 300}, {entry.Description, 200}, {protocol.DisplayValue(value), 100}}
	total := 0
	for _, word := range strings.Fields(query) {
		best, found := 0, false
		for _, field := range fields {
			if score, ok := fuzzyScore(field.text, word); ok && (!found || score+field.weight > best) {
				best, found = score+field.weight, true
			}
		}
		if !found {
			return 0, false
		}
		total += best
	}
	return total, true
}

func (w *settingsWindow) customCPUMap() bool {
	entry := w.entry("sandbox_cpu_map")
	if draft, ok := w.drafts["sandbox_cpu_map"]; ok {
		return stringValue(draft) == "custom"
	}
	return entry != nil && stringValue(savedValue(entry)) == "custom"
}

func (w *settingsWindow) fieldVisible(entry *protocol.Setting) bool {
	switch {
	case strings.HasPrefix(entry.Key, "extensions.") && !slices.Contains(extensionKeys, entry.Key):
		return false
	case entry.Key == "quota", entry.Key == "modules":
		return false
	case entry.Key == "sandbox_cpu_cores":
		return !w.customCPUMap()
	case entry.Key == "sandbox_cpu_list":
		return w.customCPUMap()
	}
	// The default model slots replace the single route settings.
	if !slices.Contains([]string{"provider", "model", "fallback", "reasoning_effort", "default_models", "provider_rotation"}, entry.Key) {
		return true
	}
	return !slices.ContainsFunc(w.snapshot.Entries, func(e protocol.Setting) bool {
		return slices.Contains(protocol.DefaultModelKeys, e.Key)
	})
}

func authRank(key string) int {
	name, ok := strings.CutPrefix(key, "auth.")
	if !ok {
		return 0
	}
	subscription := slices.ContainsFunc(protocol.Providers, func(p protocol.Provider) bool {
		return p.Name == name && (p.Login == protocol.LoginSubscription || p.Login == protocol.LoginBoth)
	})
	if subscription {
		return 0
	}
	return 1
}

func (w *settingsWindow) tabEntries(group int) []*protocol.Setting {
	if w.snapshot == nil {
		return nil
	}
	var entries []*protocol.Setting
	for index := range w.snapshot.Entries {
		if entry := &w.snapshot.Entries[index]; w.fieldVisible(entry) && tabOf(entry) == group {
			entries = append(entries, entry)
		}
	}
	priority := func(entry *protocol.Setting) int {
		if group == tabCapabilities && settingSection(entry.Key) != "General" {
			return 1
		}
		return 0
	}
	slices.SortStableFunc(entries, func(x, y *protocol.Setting) int {
		if group == tabExtensions {
			return slices.Index(extensionKeys, x.Key) - slices.Index(extensionKeys, y.Key)
		}
		return cmp.Or(priority(x)-priority(y), strings.Compare(settingSection(x.Key), settingSection(y.Key)),
			authRank(x.Key)-authRank(y.Key), cmp.Compare(x.Order, y.Order), strings.Compare(x.Key, y.Key))
	})
	return entries
}

// sections lists the rail of the active tab.
func (w *settingsWindow) sections() []string {
	switch {
	case w.searching:
		return nil
	case w.group == tabExtensions:
		return []string{"Extensions"}
	}
	var sections []string
	for _, entry := range w.tabEntries(w.group) {
		if name := settingSection(entry.Key); len(sections) == 0 || sections[len(sections)-1] != name {
			sections = append(sections, name)
		}
	}
	if w.group == tabAuth {
		for _, name := range []string{"Providers", "Usage"} {
			if !slices.Contains(sections, name) {
				sections = append(sections, name)
			}
		}
	}
	return sections
}

func (w *settingsWindow) activeSection() string {
	sections := w.sections()
	if len(sections) == 0 {
		return ""
	}
	return sections[min(w.section, len(sections)-1)]
}

func (w *settingsWindow) entries() []*protocol.Setting {
	if w.snapshot == nil {
		return nil
	}
	if w.searching {
		query := strings.TrimSpace(w.search.Text())
		type scored struct {
			score int
			entry *protocol.Setting
		}
		var found []scored
		for index := range w.snapshot.Entries {
			entry := &w.snapshot.Entries[index]
			if !w.fieldVisible(entry) {
				continue
			}
			if query == "" {
				found = append(found, scored{0, entry})
			} else if score, ok := entryScore(entry, w.valueOf(entry), query); ok {
				found = append(found, scored{score, entry})
			}
		}
		slices.SortStableFunc(found, func(x, y scored) int {
			return cmp.Or(y.score-x.score, tabOf(x.entry)-tabOf(y.entry),
				strings.Compare(settingSection(x.entry.Key), settingSection(y.entry.Key)),
				cmp.Compare(x.entry.Order, y.entry.Order), strings.Compare(x.entry.Key, y.entry.Key))
		})
		entries := make([]*protocol.Setting, len(found))
		for index, item := range found {
			entries[index] = item.entry
		}
		return entries
	}
	active := w.activeSection()
	if w.group == tabAuth && active == "Usage" {
		return nil
	}
	return slices.DeleteFunc(w.tabEntries(w.group), func(entry *protocol.Setting) bool {
		return settingSection(entry.Key) != active
	})
}

func (w *settingsWindow) usageVisible() bool {
	return w.group == tabAuth && !w.searching && w.activeSection() == "Usage"
}

func (w *settingsWindow) usageEffect() settingsEffect {
	if w.usageVisible() && !w.usageLoaded && !w.usageRequested {
		w.usageRequested = true
		return settingsEffect{kind: effectUsage}
	}
	return settingsEffect{}
}

// setUsage fills the Usage section and keeps the expanded account open.
func (w *settingsWindow) setUsage(accounts []protocol.UsageAccount) {
	var open usageRow
	if w.usageOpen >= 0 && w.usageOpen < len(w.usage) {
		open = w.usage[w.usageOpen]
	}
	w.usage, w.usageLoaded, w.usageRequested = usageRows(accounts), true, false
	w.usageOpen = slices.IndexFunc(w.usage, func(row usageRow) bool {
		return open.name != "" && row.provider == open.provider && row.name == open.name
	})
	w.selected = min(w.selected, max(0, w.fieldCount()-1))
}

func (w *settingsWindow) fieldCount() int {
	switch {
	case w.usageVisible():
		return len(w.usage)
	case w.catalogVisible():
		return len(w.catalogRows())
	}
	return len(w.entries())
}

func (w *settingsWindow) selectedSetting() *protocol.Setting {
	if w.catalogVisible() {
		if rows := w.catalogRows(); w.selected < len(rows) {
			return rows[w.selected].entry
		}
		return nil
	}
	if entries := w.entries(); w.selected < len(entries) {
		return entries[w.selected]
	}
	return nil
}

func (w *settingsWindow) openGroup(group int) {
	w.group, w.section, w.selected, w.sectionFocus = min(max(group, 0), len(settingsTabs)-1), 0, 0, false
}

func (w *settingsWindow) selectSection(name string) {
	if index := slices.Index(w.sections(), name); index >= 0 {
		w.section, w.selected, w.sectionFocus = index, 0, false
	}
}

// loosens reports whether a choice lowers protection.
func loosens(key string, current, choice jsontext.Value) bool {
	if key == "approval_policy" {
		return stringValue(choice) == "off" && !sameValue(current, choice)
	}
	rank := func(value jsontext.Value) int {
		switch stringValue(value) {
		case "allow":
			return 0
		case "ask":
			return 1
		}
		return 2
	}
	return strings.HasPrefix(key, "guard.") && rank(choice) < rank(current)
}

func (w *settingsWindow) confirmations() []string {
	if w.snapshot == nil {
		return nil
	}
	var messages []string
	for index := range w.snapshot.Entries {
		entry := &w.snapshot.Entries[index]
		value, ok := w.drafts[entry.Key]
		if !ok || entry.Confirmation == nil || !w.changed(entry) {
			continue
		}
		if entry.Key == "sandbox_ssh_agent" && value.Kind() != 't' {
			continue
		}
		// A tighter guard action has no risk.
		if strings.HasPrefix(entry.Key, "guard.") {
			if isNull(value) {
				value = entry.Default
			}
			if !loosens(entry.Key, savedValue(entry), value) {
				continue
			}
		}
		messages = append(messages, *entry.Confirmation)
	}
	return messages
}

// mergeQuota keeps the UI rows out of the protocol and keeps untouched limits.
func (w *settingsWindow) mergeQuota(changes map[string]jsontext.Value) {
	found := false
	for key := range changes {
		found = found || strings.HasPrefix(key, "quota.")
	}
	if !found {
		return
	}
	quota := map[string]jsontext.Value{}
	if entry := w.entry("quota"); entry != nil {
		saved, _ := snapshotObject(savedValue(entry))
		for key, value := range saved {
			quota[key] = value
		}
	}
	for _, name := range protocol.QuotaFields {
		key := "quota." + name
		value, ok := changes[key]
		if !ok {
			value, ok = w.drafts[key]
		}
		delete(changes, key)
		if !ok {
			continue
		}
		if isNull(value) {
			delete(quota, name)
		} else {
			quota[name] = value
		}
	}
	changes["quota"] = jsonOf(quota)
}

// apply saves the drafts with the revision of the snapshot.
func (w *settingsWindow) apply() settingsEffect {
	w.syncQuota()
	if len(w.drafts) == 0 || w.snapshot == nil {
		return settingsEffect{}
	}
	// Risk text stays visible instead of a separate review dialog.
	if risks := w.confirmations(); len(risks) > 0 {
		w.message = "Risk: " + strings.Join(risks, " ")
	}
	changes := map[string]jsontext.Value{}
	for key, value := range w.drafts {
		changes[key] = value
	}
	w.mergeQuota(changes)
	slot := false
	for key := range changes {
		slot = slot || slices.Contains(protocol.DefaultModelKeys, key)
	}
	if entry := w.entry("default_models"); slot && entry != nil && isNull(entry.Value) {
		// The first save stores every displayed slot, so none is lost.
		for index := range w.snapshot.Entries {
			row := &w.snapshot.Entries[index]
			if _, ok := changes[row.Key]; !ok && slices.Contains(protocol.DefaultModelKeys, row.Key) {
				changes[row.Key] = w.effective(row)
			}
		}
	}
	w.saving, w.discard = true, false
	return settingsEffect{kind: effectApply, update: protocol.SettingsUpdate{Revision: w.snapshot.Revision, Changes: changes}}
}

func (w *settingsWindow) openChoices(entry *protocol.Setting, value jsontext.Value) {
	choices := choicesOf(entry)
	if len(choices) == 0 {
		return
	}
	current := slices.IndexFunc(choices, func(choice jsontext.Value) bool { return sameValue(choice, value) })
	// A custom value selects the last row.
	if current < 0 && (slices.Contains([]string{"compact_after_tokens", "git.name", "git.email"}, entry.Key) || slices.Contains(protocol.RoleKeys, entry.Key)) {
		current = len(choices) - 1
	}
	w.menu = &choiceMenu{key: entry.Key, title: "Select " + settingLabel(entry.Key), current: current, selected: max(current, 0), choices: choices}
}

// openChecks shows a list setting with known choices as checkboxes.
func openChecks(entry *protocol.Setting, value jsontext.Value) *checkMenu {
	choices := choicesOf(entry)
	if len(choices) == 0 {
		return nil
	}
	current, _ := snapshotArray(value)
	checked := make([]bool, len(choices))
	for index, choice := range choices {
		checked[index] = slices.ContainsFunc(current, func(item jsontext.Value) bool { return sameValue(item, choice) })
	}
	return &checkMenu{key: entry.Key, title: "Select " + settingLabel(entry.Key), choices: choices, checked: checked}
}

// menuEffect handles the rows that open another menu.
func menuEffect(key string) (settingsEffect, bool) {
	switch {
	case key == "goals.manage":
		return settingsEffect{kind: effectGoals}, true
	case strings.HasPrefix(key, "permissions."):
		return settingsEffect{kind: effectPermissions, name: strings.TrimPrefix(key, "permissions.")}, true
	case key == "auth.openai-compatible":
		return settingsEffect{kind: effectAddEndpoint}, true
	}
	provider, ok := strings.CutPrefix(key, "auth.")
	if !ok {
		return settingsEffect{}, false
	}
	if protocol.KnownProvider(provider) {
		return settingsEffect{kind: effectAccounts, name: provider}, true
	}
	return settingsEffect{kind: effectLogin}, true
}

// modelRouteKey reports whether a route setting stores a provider/model string.
func modelRouteKey(key string) bool {
	return key == "api_proxy.provider_model" || key == "pinned_model" || slices.Contains(protocol.RoleKeys, key)
}

func (w *settingsWindow) toggleYolo() settingsEffect {
	if entry := w.entry("yolo"); entry != nil && entry.Restriction != nil {
		w.message = *entry.Restriction
		return settingsEffect{}
	}
	return settingsEffect{kind: effectYolo}
}

func (w *settingsWindow) activate(entry *protocol.Setting) settingsEffect {
	if effect, ok := menuEffect(entry.Key); ok {
		return effect
	}
	switch {
	case entry.Restriction != nil:
		w.message = *entry.Restriction
		return settingsEffect{}
	case entry.Key == "yolo":
		return w.toggleYolo()
	case entry.Key == "api_proxy.enabled":
		return settingsEffect{kind: effectProxy, enable: entry.Value.Kind() != 't'}
	case entry.Key == "provider" || entry.Key == "model" || entry.Key == "pinned_model" ||
		entry.Key == "api_proxy.provider_model" || slices.Contains(protocol.DefaultModelKeys, entry.Key):
		return settingsEffect{kind: effectModels, name: entry.Key}
	}
	value, kind := w.effective(entry), w.kindOfKey(entry.Key)
	if kind == "boolean" {
		w.drafts[entry.Key] = jsonOf(value.Kind() != 't')
		return w.apply()
	}
	if len(choicesOf(entry)) > 0 {
		if kind == "list" {
			w.checks = openChecks(entry, value)
		} else {
			w.openChoices(entry, value)
		}
		return settingsEffect{}
	}
	text := ""
	switch value.Kind() {
	case '"':
		text = stringValue(value)
	case '0':
		text = string(value)
	case '[':
		if kind == "list" {
			var items []string
			for _, item := range jsonArray(value) {
				if item.Kind() == '"' {
					items = append(items, stringValue(item))
				}
			}
			text = strings.Join(items, ",")
		}
	}
	w.edit(entry.Key, text)
	return settingsEffect{}
}

func (w *settingsWindow) edit(key, text string) {
	editor := &Editor{}
	for _, c := range text {
		editor.Insert(c)
	}
	w.message, w.editKey, w.editor = "", key, editor
	w.refreshSuggestions()
}

func parseCompaction(text string) (uint64, bool) {
	text = strings.TrimSpace(text)
	multiplier := uint64(1)
	if digits, ok := strings.CutSuffix(strings.ToLower(text), "k"); ok {
		text, multiplier = digits, 1000
	}
	value, err := strconv.ParseUint(text, 10, 64)
	if err != nil || value > ^uint64(0)/multiplier {
		return 0, false
	}
	return value * multiplier, true
}

func parseEdited(key, kind, text string) jsontext.Value {
	switch {
	case kind == "list":
		items := []string{}
		for _, item := range strings.Split(text, ",") {
			if item = strings.TrimSpace(item); item != "" {
				items = append(items, item)
			}
		}
		if key == "interface.status_segments" {
			segments := []string{}
			for _, segment := range SanitizeSegmentNames(items) {
				segments = append(segments, segment.String())
			}
			return jsonOf(segments)
		}
		return jsonOf(items)
	case kind == "number" && key == "compact_after_tokens":
		if tokens, ok := parseCompaction(text); ok {
			return jsonOf(tokens)
		}
	case kind == "quota-number" && strings.TrimSpace(text) == "":
		return jsontext.Value("null")
	case kind == "number" || kind == "quota-number":
		if value, err := strconv.ParseUint(strings.TrimSpace(text), 10, 64); err == nil {
			return jsonOf(value)
		}
	}
	return jsonOf(text)
}

func (w *settingsWindow) saveEdited(key string, value jsontext.Value) settingsEffect {
	changes := map[string]jsontext.Value{key: value}
	w.mergeQuota(changes)
	if (protocol.SettingsUpdate{Changes: changes}).Validate() != nil {
		w.message = "Invalid value. Check allowed choices, tokens, and bounds."
		if key == "git.email" {
			w.message = "Invalid email. Use name@example.com or choose Empty for <>."
		}
		return settingsEffect{}
	}
	w.drafts[key] = value
	w.editor, w.suggestions, w.suggestion = nil, nil, 0
	return w.apply()
}

func (w *settingsWindow) loosening(key string, choice jsontext.Value) (string, bool) {
	entry := w.entry(key)
	if entry == nil || entry.Confirmation == nil || !loosens(key, w.effective(entry), choice) {
		return "", false
	}
	return *entry.Confirmation, true
}

// confirmChoiceFirst holds a choice that lowers protection until "y".
func (w *settingsWindow) confirmChoiceFirst(key string, value jsontext.Value) bool {
	warning, ok := w.loosening(key, value)
	if ok {
		w.message, w.confirmText, w.confirmYes = "", warning, false
		w.confirmKey, w.confirmValue = key, value
	}
	return ok
}

func (w *settingsWindow) choose(menu *choiceMenu, choice jsontext.Value) settingsEffect {
	w.message = ""
	text := stringValue(choice)
	switch {
	case menu.key == "tools.profile":
		return w.selectProfile(text)
	case (menu.key == "git.name" || menu.key == "git.email") && text == "Custom":
		current := ""
		if entry := w.entry(menu.key); entry != nil {
			current = stringValue(w.effective(entry))
		}
		w.edit(menu.key, current)
		return settingsEffect{}
	case slices.Contains(protocol.RoleKeys, menu.key) && text == "Custom":
		return settingsEffect{kind: effectModels, name: menu.key}
	case menu.key == "compact_after_tokens" && text == "Custom":
		current := "0"
		if entry := w.entry(menu.key); entry != nil {
			current = protocol.DisplayValue(w.effective(entry))
		}
		w.edit(menu.key, current)
		return settingsEffect{}
	}
	if w.confirmChoiceFirst(menu.key, choice) {
		return settingsEffect{}
	}
	w.drafts[menu.key] = choice
	return w.apply()
}

func (m *choiceMenu) visible() []int {
	needle := strings.ToLower(strings.TrimSpace(m.filter))
	var found []int
	for index, choice := range m.choices {
		if strings.Contains(strings.ToLower(settingValueLabel(m.key, choice)), needle) {
			found = append(found, index)
		}
	}
	return found
}

func (m *checkMenu) visible() []int {
	needle := strings.ToLower(strings.TrimSpace(m.filter))
	var found []int
	for index, choice := range m.choices {
		if strings.Contains(strings.ToLower(protocol.DisplayValue(choice)), needle) {
			found = append(found, index)
		}
	}
	return found
}

func (m *checkMenu) name(index int) string { return stringValue(m.choices[index]) }

func (m *checkMenu) index(name string) int {
	return slices.IndexFunc(m.choices, func(choice jsontext.Value) bool { return stringValue(choice) == name })
}

func (m *checkMenu) has(name string) bool {
	index := m.index(name)
	return index >= 0 && m.checked[index]
}

func (m *checkMenu) set(name string, value bool) bool {
	index := m.index(name)
	if index < 0 || m.checked[index] == value {
		return false
	}
	m.checked[index] = value
	return true
}

func (m *checkMenu) optional(index int) bool {
	return m.key == "tools" && !slices.Contains(protocol.MinimalToolChoices, m.name(index))
}

// sectionStart names the heading above the first row of each tool group.
func (m *checkMenu) sectionStart(index int) string {
	if m.key != "tools" {
		return ""
	}
	group := toolGroup(m.name(index))
	for _, candidate := range m.visible() {
		if toolGroup(m.name(candidate)) != group {
			continue
		}
		if candidate != index {
			return ""
		}
		if group == "Extra Tools" {
			return extraToolsHeading(m.has("discover_resources"))
		}
		return group
	}
	return ""
}

// rowEnabled locks optional tools until discovery is on.
func (m *checkMenu) rowEnabled(index int) bool {
	return !m.optional(index) || m.name(index) == "discover_resources" || m.has("discover_resources")
}

func (m *checkMenu) toggle(index int) {
	name := m.name(index)
	if name == "" {
		return
	}
	if !m.rowEnabled(index) {
		m.set("discover_resources", true)
		m.checked[index] = true
		m.note = "Added discover_resources and " + name + "."
		m.dependency(name, true)
		return
	}
	next := !m.checked[index]
	m.checked[index] = next
	if m.key == "tools" {
		if name == "discover_resources" && !next {
			m.clearOptional()
		}
		m.dependency(name, next)
	}
}

func (m *checkMenu) clearOptional() {
	var cleared []string
	for index := range m.choices {
		if m.optional(index) && m.name(index) != "discover_resources" && m.checked[index] {
			m.checked[index] = false
			cleared = append(cleared, m.name(index))
		}
	}
	if len(cleared) > 0 {
		m.note = "Cleared " + strings.Join(cleared, ", ") + " because discover_resources is off."
	}
}

// dependency turns off the tools that need bash, or turns bash on for them.
func (m *checkMenu) dependency(name string, next bool) {
	var changed []string
	switch {
	case name == "bash" && !next:
		for _, dependent := range []string{"jobs", "service", "checks"} {
			if m.set(dependent, false) {
				changed = append(changed, dependent)
			}
		}
		if len(changed) > 0 {
			m.note = "Cleared " + strings.Join(changed, " and ") + " because bash is off."
		}
	case next && (name == "checks" || name == "jobs" || name == "service"):
		if name == "checks" && m.set("jobs", true) {
			changed = append(changed, "jobs")
		}
		if m.set("bash", true) {
			changed = append(changed, "bash")
		}
		if len(changed) > 0 {
			m.note = "Added " + strings.Join(changed, " and ") + " for " + name + "."
		}
	}
}

func (m *checkMenu) normalize() {
	if !m.has("discover_resources") {
		m.clearOptional()
	}
	var added, cleared, notes []string
	if !m.has("bash") {
		for _, dependent := range []string{"jobs", "service", "checks"} {
			if m.set(dependent, false) {
				cleared = append(cleared, dependent)
			}
		}
	}
	if m.has("checks") && m.set("jobs", true) {
		added = append(added, "jobs")
	}
	if (m.has("checks") || m.has("jobs") || m.has("service")) && m.set("bash", true) {
		added = append(added, "bash")
	}
	if len(added) > 0 {
		notes = append(notes, "Added "+strings.Join(added, ", ")+" for tool dependencies.")
	}
	if len(cleared) > 0 {
		notes = append(notes, "Cleared "+strings.Join(cleared, ", ")+" because bash is off.")
	}
	if len(notes) > 0 {
		m.note = strings.Join(notes, " ")
	}
}

// values are the checked choices in menu order.
func (m *checkMenu) values() jsontext.Value {
	if m.key == "tools" {
		m.normalize()
	}
	values := []jsontext.Value{}
	for index, choice := range m.choices {
		if m.checked[index] {
			values = append(values, choice)
		}
	}
	return jsonOf(values)
}

// toolProfile names an exact preset set, or Custom.
func toolProfile(value jsontext.Value) string {
	items, _ := snapshotArray(value)
	var names []string
	for _, item := range items {
		if item.Kind() != '"' {
			return "Custom"
		}
		names = append(names, stringValue(item))
	}
	slices.Sort(names)
	for _, preset := range []struct {
		name  string
		tools []string
	}{{"Default", protocol.DefaultTools}, {"Minimal", protocol.MinimalToolChoices}} {
		if slices.Equal(names, slices.Sorted(slices.Values(preset.tools))) {
			return preset.name
		}
	}
	return "Custom"
}

func toolsSummary(value jsontext.Value) string {
	items, _ := snapshotArray(value)
	return fmt.Sprintf("%s · %d enabled", toolProfile(value), len(items))
}

func (m *checkMenu) profile() string {
	values := []jsontext.Value{}
	for index, choice := range m.choices {
		if m.checked[index] {
			values = append(values, choice)
		}
	}
	return toolProfile(jsonOf(values))
}

// cycleProfile switches between the Default and Minimal presets.
func (m *checkMenu) cycleProfile() {
	if m.key != "tools" {
		return
	}
	name, tools := "Default", protocol.DefaultTools
	if m.profile() == "Default" {
		name, tools = "Minimal", protocol.MinimalToolChoices
	}
	for index := range m.choices {
		m.checked[index] = slices.Contains(tools, m.name(index))
	}
	m.note = name + " profile applied."
}

// directorySuggestions lists directories that complete one path token.
func directorySuggestions(token, workspace, home string) []string {
	base, rest := workspace, token
	switch {
	case token == "~":
		base, rest = home, ""
	case strings.HasPrefix(token, "~/"):
		base, rest = home, token[2:]
	case strings.HasPrefix(token, "/"):
		base, rest = "/", token[1:]
	}
	if base == "" {
		return nil
	}
	slash := strings.LastIndexByte(rest, '/')
	directory, leaf := filepath.Join(base, rest[:slash+1]), strings.ToLower(rest[slash+1:])
	entries, err := os.ReadDir(directory)
	if err != nil {
		return nil
	}
	var names []string
	for _, entry := range entries {
		info, err := os.Stat(filepath.Join(directory, entry.Name()))
		if err == nil && info.IsDir() && strings.HasPrefix(strings.ToLower(entry.Name()), leaf) {
			names = append(names, entry.Name())
		}
	}
	slices.SortFunc(names, func(x, y string) int {
		return cmp.Or(strings.Compare(strings.ToLower(x), strings.ToLower(y)), strings.Compare(x, y))
	})
	names = names[:min(len(names), 8)]
	for index, name := range names {
		names[index] = filepath.Join(directory, name) + "/"
	}
	return names
}

// refreshSuggestions completes only the read-only paths editor.
func (w *settingsWindow) refreshSuggestions() {
	w.suggestions, w.suggestion = nil, 0
	if w.editor == nil || w.editKey != "read_only_roots" {
		return
	}
	text := w.editor.Text()
	token := strings.TrimSpace(text[strings.LastIndexByte(text, ',')+1:])
	workspace := ""
	if entry := w.entry("workspace"); entry != nil {
		workspace = stringValue(w.valueOf(entry))
	}
	w.suggestions = directorySuggestions(token, workspace, os.Getenv("HOME"))
}

func (w *settingsWindow) completeSuggestion() {
	if len(w.suggestions) == 0 {
		return
	}
	index := w.suggestion % len(w.suggestions)
	text := w.editor.Text()
	head := strings.LastIndexByte(text, ',') + 1
	leading := len(text[head:]) - len(strings.TrimLeftFunc(text[head:], unicode.IsSpace))
	updated := text[:head+leading] + w.suggestions[index]
	w.editor.Clear()
	for _, c := range updated {
		w.editor.Insert(c)
	}
	w.suggestion = (index + 1) % len(w.suggestions)
}
