package harness

import (
	"encoding/json/v2"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/models"
)

func snapshotText(value string, limit int) string {
	count := 0
	for index, r := range value {
		if count == limit {
			return value[:index]
		}
		_ = r
		count++
	}
	return value
}

func metadataText(value string, limit int) string {
	var out strings.Builder
	count := 0
	for _, r := range value {
		if count == limit {
			break
		}
		if !unicode.IsControl(r) {
			out.WriteRune(r)
			count++
		}
	}
	return out.String()
}

func visibleImageLabels(message models.Message) []string {
	out := []string{}
	for _, image := range message.Images {
		if len(out) == models.MaxImagesPerMessage {
			break
		}
		if image.Source == nil {
			continue
		}
		source := *image.Source
		if source == "" || len(source) > 1024 ||
			strings.IndexFunc(source, unicode.IsControl) >= 0 ||
			strings.HasPrefix(source, "/") ||
			strings.Contains("/"+source+"/", "/../") {
			continue
		}
		out = append(out, source)
	}
	return out
}

func (a *Application) snapshotIndexes() []int {
	const snapshotMessages = 16
	const interactionMessages = 512
	const interactionChars = 64 * 1024
	const messageChars = 4096
	end := len(a.history)
	prompt := -1
	for index := end - 1; index >= 0; index-- {
		if a.history[index].Role == "user" {
			prompt = index
			break
		}
	}
	chosen := []int{}
	carried := 0
	for index := end - 1; index >= 0; index-- {
		cost := len([]rune(snapshotText(a.history[index].Text, messageChars)))
		newest := len(chosen) < snapshotMessages
		interaction := prompt >= 0 && index >= prompt && len(chosen) < interactionMessages && carried < interactionChars
		if !newest && !interaction {
			break
		}
		carried += cost
		chosen = append(chosen, index)
	}
	if prompt >= 0 {
		found := false
		for _, index := range chosen {
			if index == prompt {
				found = true
				break
			}
		}
		if !found {
			chosen = append(chosen, prompt)
		}
	}
	for left, right := 0, len(chosen)-1; left < right; left, right = left+1, right-1 {
		chosen[left], chosen[right] = chosen[right], chosen[left]
	}
	return chosen
}

func (a *Application) snapshotMessages(chosen []int) []map[string]any {
	messages := []map[string]any{}
	skillBudget := 128 * 1024
	for _, index := range chosen {
		message := a.history[index]
		text := message.Text
		skills := []map[string]string{}
		if message.Role == "user" {
			remainder, parsed := SplitSkillEnvelopes(text)
			text = remainder
			for _, skill := range parsed {
				if skillBudget == 0 {
					break
				}
				body := snapshotText(skill[1], skillBudget)
				skillBudget -= len(body)
				skills = append(skills, map[string]string{"name": skill[0], "text": body})
			}
		}
		messages = append(messages, map[string]any{
			"role": message.Role, "text": snapshotText(text, 4096), "is_error": message.IsError,
			"skills": skills, "images": visibleImageLabels(message),
		})
	}
	return messages
}

func (a *Application) routeRole() string {
	if a.config.Provider == nil {
		return "none"
	}
	if a.config.DefaultModels != nil {
		for _, route := range a.config.DefaultModels.Routes() {
			if route.Route.Provider == *a.config.Provider && route.Route.Model == a.config.ModelID() {
				return route.Slot
			}
		}
		return "custom"
	}
	primary := a.primaryProvider != nil && *a.config.Provider == *a.primaryProvider &&
		a.primaryModel != nil && a.config.ModelID() == *a.primaryModel &&
		((a.config.Endpoint == nil && a.primaryEndpoint == nil) ||
			(a.config.Endpoint != nil && a.primaryEndpoint != nil && *a.config.Endpoint == *a.primaryEndpoint))
	if primary {
		return "primary"
	}
	if fallback := a.config.Fallback; fallback != nil && fallback.Provider == *a.config.Provider && fallback.Model == a.config.ModelID() {
		return "fallback"
	}
	return "custom"
}

func routeLabel(route *RoleRoute) any {
	if route == nil {
		return nil
	}
	return ProviderName(route.Provider) + "/" + route.Model
}

// reasoningLevels lists the levels for display. It never waits for the network:
// a compatible endpoint shows its cached list and refreshes it in the background.
func (a *Application) reasoningLevels() []string {
	out := []string{}
	kind, model := a.activeRouteLocked()
	if a.config.Script != nil || kind == nil {
		return out
	}
	levels := CachedReasoningLevelsForEndpoint(*kind, a.config.StateDir, model, compatibleEndpoint(&a.config, *kind))
	for _, level := range levels {
		out = append(out, level.String())
	}
	return out
}

// Snapshot renders the trusted session state for clients.
func (a *Application) Snapshot() map[string]any {
	a.mu.RLock()
	defer a.mu.RUnlock()
	pageCount, lastPage := a.session.pageSnapshot()
	historyBytes := a.historyByteCountLocked()
	input, output, cacheRead, cacheWrite := a.session.UsageTotals()
	promptTokens := input + cacheRead + cacheWrite
	active := a.provider.Model()
	chosen := a.snapshotIndexes()
	skills := []map[string]any{}
	for _, skill := range a.skills {
		skills = append(skills, map[string]any{
			"name": metadataText(skill.Name, 64), "description": metadataText(skill.Description, 256),
			"model_invocable": skill.ModelInvocable,
		})
	}
	var provider any
	var model any
	if a.config.Provider != nil {
		provider = ProviderName(*a.config.Provider)
	}
	if a.config.Model != nil {
		model = *a.config.Model
	}
	var account any
	if a.config.Provider != nil {
		if credentialID := (*a.config.Provider).CredentialID(); credentialID != "" {
			if snapshot, err := CredentialStore(a.config.StateDir).Snapshot(); err == nil {
				if selected, ok := snapshot.Active(credentialID, models.Now()); ok {
					account = selected.ID
				}
			}
		}
	}
	var permissionMode any
	if a.config.PermissionMode != nil {
		permissionMode = string(*a.config.PermissionMode)
	}
	var profile any
	if a.config.Profile != nil {
		profile = string(*a.config.Profile)
	}
	var reasoning any
	if a.config.ReasoningEffort != nil {
		reasoning = a.config.ReasoningEffort.String()
	}
	var readOnlyReason any
	if a.readOnlyReason != nil {
		readOnlyReason = *a.readOnlyReason
	}
	delegationAgents := []any{}
	if a.delegation != nil {
		for _, event := range a.delegation.Status() {
			delegationAgents = append(delegationAgents, event)
		}
	}
	var manifest any
	if err := json.Unmarshal([]byte(NativeManifest(&a.config)), &manifest); err != nil {
		manifest = map[string]any{"error": err.Error()}
	}
	fallback := routeLabel(a.config.Fallback)
	if a.config.DefaultModels != nil {
		if a.config.DefaultModels.Secondary != nil {
			fallback = routeLabel(&RoleRoute{
				Provider: a.config.DefaultModels.Secondary.Provider, Model: a.config.DefaultModels.Secondary.Model,
			})
		} else {
			fallback = nil
		}
	}
	inspectionTools := []string{}
	if a.readOnlyHost {
		inspectionTools = []string{"read", "inspect"}
	}
	effectiveTools := a.config.EffectiveTools()
	if effectiveTools == nil {
		effectiveTools = []string{}
	}
	snapshot := map[string]any{
		"agent_backend": manifest, "page_count": pageCount, "page": lastPage,
		"session": a.sessionID, "state_dir": a.config.StateDir, "auto_resumed": a.autoResumed,
		"workspace": a.config.Workspace, "provider": provider, "account": account,
		"model": model, "reasoning_effort": reasoning, "raw_history_bytes": historyBytes,
		"usage": map[string]uint64{
			"input_tokens": input, "output_tokens": output, "cache_read_tokens": cacheRead,
			"cache_write_tokens": cacheWrite, "prompt_tokens": promptTokens,
		},
		"quota": nil, "resource_quota": a.environment.Quota(),
		"mode": string(a.config.Mode), "yolo": a.config.Yolo, "permission_mode": permissionMode,
		"approval_policy": string(a.approvalMode), "profile": profile,
		"sandbox_next": a.EffectiveBackend(), "sandbox_configured": a.config.Backend,
		"isolation": a.environment.Isolation(), "tools": effectiveTools, "adhd": a.config.ADHD,
		"skills": skills, "delegation": map[string]any{
			"enabled": a.config.DelegationEnabled, "max_subagents": a.config.MaxSubagents,
			"agents": delegationAgents,
		},
		"route_role": a.routeRole(), "fallback": fallback,
		"messages": a.snapshotMessages(chosen), "history_entries": len(a.history),
		"snapshot_truncated": len(chosen) < len(a.history), "read_only_host": a.readOnlyHost,
		"mode_locked": a.readOnlyHost, "read_only_reason": readOnlyReason,
		"inspection_tools": inspectionTools,
		"default_models":   a.config.EffectiveDefaultModels(), "reasoning_efforts": a.reasoningLevels(),
		"compact_policy": map[string]any{
			"percent": a.config.CompactThresholdPct, "absolute": a.config.CompactAfterTokens,
			"reserve": a.config.CompactReserveTokens,
		},
	}
	if active.ContextTokens > 0 {
		snapshot["context_limit"] = active.ContextTokens
	}
	if limit := a.context.CompactionLimit(); limit > 0 {
		snapshot["compact_limit"] = limit
	}
	if used, estimated, known := a.session.LastContextSize(); known {
		snapshot["context_used"] = used
		snapshot["context_estimated"] = estimated
		if active.ContextTokens > 0 {
			snapshot["context_percent"] = float64(used) * 100 / float64(active.ContextTokens)
		}
	}
	return snapshot
}
