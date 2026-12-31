package harness

import (
	"cmp"
	"errors"
	"fmt"
	"os"
	"slices"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// accountRoute maps an account pool name to the public provider route name.
func accountRoute(pool string) string {
	if pool == models.Compatible.CredentialID() {
		return ProviderName(models.Compatible)
	}
	return pool
}

func accountPool(provider string) string {
	if provider == ProviderName(models.Compatible) {
		return models.Compatible.CredentialID()
	}
	if kind, ok := models.ParseKind(provider); ok {
		return kind.CredentialID()
	}
	return provider
}

// ListAccountSummaries returns sanitized account rows without credentials.
func ListAccountSummaries(stateDir string, provider *string) ([]protocol.AccountSummary, error) {
	snapshot, err := CredentialStore(stateDir).Snapshot()
	if err != nil {
		return nil, err
	}
	groups := map[string][]models.AccountInfo{}
	if provider != nil {
		pool := accountPool(*provider)
		infos := snapshot.Infos(pool)
		if len(infos) > 0 {
			groups[pool] = infos
		}
	} else {
		groups = snapshot.AllInfos()
	}
	at := models.Now()
	keys := make([]string, 0, len(groups))
	for key := range groups {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	accounts := []protocol.AccountSummary{}
	for _, pool := range keys {
		activeID := ""
		if active, ok := snapshot.Active(pool, at); ok {
			activeID = active.ID
		}
		for _, info := range groups[pool] {
			summary := protocol.AccountSummary{
				Provider: accountRoute(pool), AccountID: info.ID, Label: info.Label,
				Kind: info.Kind, Active: info.ID == activeID,
				RemainingPercent: info.RemainingPercent, CooldownUntil: info.CooldownUntil,
				ExpiresAt: info.ExpiresAt,
			}
			switch info.State {
			case models.HealthQuota:
				summary.Status = protocol.AccountQuotaExhausted
			case models.HealthError:
				summary.Status = protocol.AccountError
			default:
				summary.Status = protocol.AccountOK
			}
			if info.LastUsedAt > 0 {
				last := info.LastUsedAt
				summary.LastUsedAt = &last
			}
			accounts = append(accounts, summary)
		}
	}
	return accounts, nil
}

// SelectAccount selects one stored account for a provider.
func SelectAccount(stateDir, provider, id string) error {
	return CredentialStore(stateDir).Select(accountPool(provider), id)
}

// RemoveAccount removes one stored account and its secret material.
func RemoveAccount(stateDir, provider, id string) error {
	removed, err := CredentialStore(stateDir).RemoveAccount(accountPool(provider), id)
	if err != nil {
		return err
	}
	if !removed {
		return errors.New("account does not exist")
	}
	return nil
}

// MoveAccount moves one account in provider priority order.
func MoveAccount(stateDir, provider, id string, delta int) error {
	moved, err := CredentialStore(stateDir).MoveAccount(accountPool(provider), id, int(delta))
	if err != nil {
		return err
	}
	if !moved {
		return errors.New("account does not exist or cannot move")
	}
	return nil
}

func configuredRoutes(config *Config, snapshot *models.Snapshot) map[string]bool {
	configured := map[string]bool{}
	for _, kind := range []models.Kind{
		models.Codex, models.Claude, models.CommandCode, models.CommandCodeSub,
		models.OpenAI, models.Anthropic, models.OpenCode, models.OpenCodeGo,
	} {
		stored := len(snapshot.Accounts(kind.CredentialID())) > 0
		variable := kind.APIKeyVariable()
		fromEnv := variable != "" && strings.TrimSpace(os.Getenv(variable)) != ""
		configured[ProviderName(kind)] = stored || fromEnv
	}
	for _, endpoint := range compatibleEndpoints(config) {
		configured[ProviderName(endpoint.Kind)] = true
	}
	return configured
}

func tokenLabel(tokens *uint) string {
	if tokens == nil {
		return "?"
	}
	value := *tokens
	if value >= 1_000_000 {
		text := strconv.FormatFloat(float64(value)/1_000_000, 'f', 2, 64)
		text = strings.TrimRight(strings.TrimRight(text, "0"), ".")
		return text + "M"
	}
	if value >= 1_000 {
		return strconv.FormatUint(uint64(value/1_000), 10) + "k"
	}
	return strconv.FormatUint(uint64(value), 10)
}

func billingLabel(kind models.Kind, snapshot *models.Snapshot) string {
	if kind == models.OpenCodeGo {
		if account, ok := snapshot.Active(kind.CredentialID(), models.Now()); ok && account.Credential.OAuth != nil {
			return "Go subscription (OAuth)"
		}
	}
	return kind.BillingLabel()
}

// humanizeModelID names a discovered model from its identifier.
func humanizeModelID(id string) string {
	words := strings.FieldsFunc(id, func(r rune) bool { return r == '-' || r == '_' || r == '.' })
	for index, word := range words {
		if slices.ContainsFunc([]string{"ai", "api", "glm", "gpt", "llm", "mcp"}, func(a string) bool { return strings.EqualFold(a, word) }) {
			words[index] = strings.ToUpper(word)
		} else {
			first, size := utf8.DecodeRuneInString(word)
			words[index] = string(unicode.ToUpper(first)) + word[size:]
		}
	}
	return strings.Join(words, " ")
}

// modelRow is one /model row. A discovery or custom row carries only what is known.
type modelRow struct {
	kind            models.Kind
	id, name        string
	context, output *uint
	efforts         []string
	known, project  bool
}

type modelRows []modelRow

func (rows modelRows) has(kind models.Kind, id string) bool {
	return slices.ContainsFunc(rows, func(row modelRow) bool { return row.kind == kind && row.id == id })
}

func (rows *modelRows) add(row modelRow) {
	if !rows.has(row.kind, row.id) {
		*rows = append(*rows, row)
	}
}

func catalogRow(entry models.CatalogModel) modelRow {
	context, output := uint(entry.ContextTokens), uint(entry.OutputTokens)
	return modelRow{entry.Provider, entry.ID, entry.Name, &context, &output, models.ReasoningLevels(entry), true, false}
}

// currentRow describes a route that no list names.
func currentRow(kind models.Kind, id string) modelRow {
	if entry, ok := models.FindModel(kind, id); ok {
		return catalogRow(entry)
	}
	return modelRow{kind: kind, id: id, name: id}
}

// addDiscovered fills identities the bundled catalog does not know. It can
// wait for providers. OpenCode Go keeps a default row when discovery fails.
func addDiscovered(config *Config, snapshot *models.Snapshot, rows *modelRows) {
	endpoints := compatibleEndpoints(config)
	kinds := []models.Kind{models.OpenAI}
	for _, endpoint := range endpoints {
		kinds = append(kinds, endpoint.Kind)
	}
	kinds = append(kinds, models.Anthropic, models.OpenCode, models.OpenCodeGo)
	discovered, fallback := false, false
	for _, kind := range kinds {
		var environment *string
		if value, ok := os.LookupEnv(kind.APIKeyVariable()); ok {
			environment = &value
		}
		var endpoint *string
		_, compatible := kind.Endpoint()
		if compatible {
			for _, known := range endpoints {
				if known.Kind == kind {
					endpoint = &known.URL
				}
			}
		} else {
			if !discoveryConfiguredWith(kind, snapshot, environment) {
				continue
			}
			compatibleProvider := false
			if config.Provider != nil {
				_, compatibleProvider = config.Provider.Endpoint()
			}
			if !compatibleProvider {
				endpoint = config.Endpoint
			}
		}
		cache := LoadDiscovery(config.StateDir)
		report, err := listBlockingWithCredentials(kind, config.StateDir, snapshot, environment, endpoint, &cache)
		if err != nil || len(report.Models) == 0 {
			fallback = fallback || kind == models.OpenCodeGo
			continue
		}
		discovered = discovered || kind == models.OpenCodeGo
		for _, model := range report.Models {
			var efforts []string
			if model.ReasoningEfforts != nil {
				efforts = *model.ReasoningEfforts
			}
			rows.add(modelRow{kind: kind, id: model.ID, name: humanizeModelID(model.ID),
				context: model.ContextTokens, output: model.OutputTokens, efforts: efforts,
				known: model.ContextTokens != nil || model.OutputTokens != nil || model.ReasoningEfforts != nil})
		}
	}
	if fallback && !discovered && !slices.ContainsFunc(*rows, func(row modelRow) bool { return row.kind == models.OpenCodeGo }) {
		defaults := *config
		kind := models.OpenCodeGo
		defaults.Provider, defaults.Model = &kind, nil
		rows.add(currentRow(kind, defaults.ModelID()))
	}
}

// ListModelRows renders the model picker rows for the current route. It can
// wait for providers, so callers run it outside the request loop.
func ListModelRows(config *Config, current string) ([]map[string]any, error) {
	if config.Script != nil {
		return []map[string]any{{
			"provider": "scripted", "id": current, "name": "Scripted",
			"context_tokens": nil, "output_tokens": nil, "reasoning_efforts": []string{},
			"label": "Scripted · offline fixture", "current": true,
		}}, nil
	}
	snapshot, _ := CredentialStore(config.StateDir).Snapshot()
	var rows modelRows
	bundled := models.AllModels()
	for _, kind := range []models.Kind{
		models.Codex, models.Claude, models.CommandCode, models.CommandCodeSub,
		models.OpenAI, models.Anthropic, models.OpenCode, models.OpenCodeGo,
	} {
		for _, entry := range bundled {
			if entry.Provider == kind {
				rows.add(catalogRow(entry))
			}
		}
	}
	workspace, err := readWorkspaceModels(config.Workspace)
	if err != nil {
		return nil, err
	}
	legacy, err := readLegacyModels(config.StateDir)
	if err != nil {
		return nil, err
	}
	for _, saved := range append(workspace, legacy...) {
		rows.add(modelRow{kind: saved.Kind, id: saved.Model, name: saved.Model, project: true})
	}
	addDiscovered(config, &snapshot, &rows)
	if config.Provider != nil && current != "" && !rows.has(*config.Provider, current) {
		rows.add(currentRow(*config.Provider, current))
	}
	configured := configuredRoutes(config, &snapshot)
	anyConfigured := false
	for _, ready := range configured {
		anyConfigured = anyConfigured || ready
	}
	values := []map[string]any{}
	for _, row := range rows {
		provider := ProviderName(row.kind)
		isCurrent := config.Provider != nil && *config.Provider == row.kind && row.id == current
		if anyConfigured && !configured[provider] && !isCurrent {
			continue
		}
		efforts := append([]string{}, row.efforts...)
		reasoning, project := "unknown", ""
		if row.known {
			reasoning = cmp.Or(strings.Join(efforts, ","), "none")
		}
		if row.project {
			project = " · project"
		}
		value := map[string]any{
			"provider": provider, "id": row.id, "name": row.name, "context_tokens": row.context,
			"output_tokens": row.output, "reasoning_efforts": efforts, "current": isCurrent,
			"catalog": row.project, "configured": configured[provider],
			"label": fmt.Sprintf("%s · %s (%s) · ctx %s / out %s · reasoning: %s%s · %s",
				provider, row.name, row.id, tokenLabel(row.context), tokenLabel(row.output),
				reasoning, project, billingLabel(row.kind, &snapshot)),
		}
		if isCurrent {
			values = slices.Insert(values, 0, value)
		} else {
			values = append(values, value)
		}
	}
	return values, nil
}
