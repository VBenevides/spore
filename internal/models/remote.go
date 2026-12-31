package models

// Public model catalog refresh. No credential is sent. An entry cannot name an
// endpoint or a route that the bundle does not have.

import (
	"context"
	"maps"
	"net/http"
	"slices"
	"strings"
	"time"
)

// Catalog refresh limits.
const (
	CatalogBaseURL      = "https://pi.dev/api/models/providers"
	maxCatalogBytes     = 2 << 20
	maxCatalogEntries   = 512
	maxETagBytes        = 256
	maxCatalogRedirects = 3
)

// CatalogSource is one public catalog and the routes that it feeds.
type CatalogSource struct {
	ID     string
	Routes []Kind
}

// CatalogSources lists the public catalogs. Command Code has none.
var CatalogSources = []CatalogSource{
	{"openai-codex", []Kind{Codex}},
	{"anthropic", []Kind{Claude, Anthropic}},
	{"openai", []Kind{OpenAI}},
	{"opencode-go", []Kind{OpenCodeGo}},
}

// CatalogFetch is the answer of one catalog request.
type CatalogFetch struct {
	// NotModified means that the stored copy is current.
	NotModified bool
	ETag        string
	Models      []CatalogModel
}

// transport is the stored wire name. All Go models use Chat Completions.
func (s CatalogSource) transport(api string) string {
	switch {
	case s.ID == "openai-codex" && api == "openai-codex-responses",
		s.ID == "anthropic" && api == "anthropic-messages",
		s.ID == "openai" && (api == "openai-responses" || api == "openai-completions"):
		return api
	case s.ID == "opencode-go" && (api == "anthropic-messages" || api == "google-generative-ai" ||
		api == "openai-completions" || api == "openai-responses"):
		return "openai-chat"
	}
	return ""
}

func catalogText(v value, limit int) (string, bool) {
	text, ok := v.str()
	return text, ok && plainText(text, limit)
}

// levelMap ignores unknown levels. Any other bad value rejects the entry.
func levelMap(entry value) (map[string]*string, bool) {
	out := map[string]*string{}
	raw := entry.get("thinkingLevelMap")
	if raw.isNull() {
		return out, true
	}
	levels, ok := raw.object()
	if !ok {
		return nil, false
	}
	for name := range maps.Keys(levels) {
		if !slices.Contains(levelNames, name) {
			continue
		}
		item := raw.get(name)
		if item.isNull() {
			out[name] = nil
			continue
		}
		text, ok := catalogText(item, maxFieldBytes)
		if !ok {
			return nil, false
		}
		out[name] = &text
	}
	return out, true
}

func (s CatalogSource) chatModel(key *string, entry value) (CatalogModel, bool) {
	var none CatalogModel
	id, hasID := entry.get("id").str()
	if entry.get("type").text() != "chat" || !hasID {
		return none, false
	}
	if key != nil && *key != id && strings.TrimPrefix(*key, "chat:") != id {
		return none, false
	}
	if provider, ok := entry.get("provider").str(); !ok || provider != s.ID {
		return none, false
	}
	model := CatalogModel{Provider: s.Routes[0], ID: id, SupportsReasoningEffort: true}
	if entry.has("reasoning") {
		reasoning, ok := entry.get("reasoning").x.(bool)
		if !ok {
			return none, false
		}
		model.Reasoning = reasoning
	}
	compat := entry.get("compat")
	if _, ok := compat.object(); !ok && !compat.isNull() {
		return none, false
	}
	flag := func(name string, set *bool) bool {
		v := compat.get(name)
		if v.isNull() {
			return true
		}
		b, ok := v.x.(bool)
		*set = b
		return ok
	}
	if !flag("forceAdaptiveThinking", &model.ForceAdaptiveThinking) ||
		!flag("supportsReasoningEffort", &model.SupportsReasoningEffort) {
		return none, false
	}
	if format := compat.get("thinkingFormat"); !format.isNull() {
		text, ok := catalogText(format, maxFieldBytes)
		if !ok {
			return none, false
		}
		model.ThinkingFormat = &text
	}
	name, nameOK := catalogText(entry.get("name"), maxNameBytes)
	context, output := plausibleTokens(entry.get("contextWindow")), plausibleTokens(entry.get("maxTokens"))
	levels, levelsOK := levelMap(entry)
	api, apiOK := entry.get("api").str()
	if !nameOK || !levelsOK || !apiOK || context == nil || output == nil {
		return none, false
	}
	model.Name, model.API, model.ThinkingLevelMap = name, s.transport(api), levels
	model.ContextTokens, model.OutputTokens = *context, *output
	return model, ValidCatalogModel(model)
}

// ParseCatalog converts one public catalog into entries for its routes. A list
// without a usable chat model is an error, so a hostile answer cannot replace a
// stored list.
func ParseCatalog(source CatalogSource, body []byte) ([]CatalogModel, error) {
	v, err := parseValue(body)
	if err != nil {
		return nil, ProviderError("model catalog is not valid JSON")
	}
	// A list, {"models": [...]}, or an object of entries keyed by id.
	type entry struct {
		key *string
		v   value
	}
	var entries []entry
	list, isList := v.array()
	if !isList {
		list, isList = v.get("models").array()
	}
	if isList {
		for _, item := range list {
			entries = append(entries, entry{nil, item})
		}
	} else if members, ok := v.object(); ok {
		for _, key := range slices.Sorted(maps.Keys(members)) {
			entries = append(entries, entry{&key, v.get(key)})
		}
	}
	if len(entries) > maxCatalogEntries {
		return nil, ProviderError("model catalog is too large")
	}
	seen := map[string]bool{}
	var models []CatalogModel
	for _, item := range entries {
		model, ok := source.chatModel(item.key, item.v)
		if !ok || seen[model.ID] {
			continue
		}
		seen[model.ID] = true
		for _, route := range source.Routes {
			model.Provider = route
			models = append(models, model)
		}
	}
	if len(models) == 0 {
		return nil, ProviderError("model catalog contains no usable chat model")
	}
	return models, nil
}

func validETag(text string) bool {
	return text != "" && len(text) <= maxETagBytes &&
		!strings.ContainsFunc(text, func(r rune) bool { return r < ' ' || r > '~' })
}

// Only HTTPS redirects are followed, so a catalog cannot be downgraded.
func catalogRedirect(request *http.Request, via []*http.Request) error {
	if len(via) >= maxCatalogRedirects || request.URL.Scheme != "https" {
		return http.ErrUseLastResponse
	}
	return nil
}

// FetchCatalog reads one public catalog.
func FetchCatalog(ctx context.Context, base string, source CatalogSource, etag string) (result CatalogFetch, failure error) {
	var none CatalogFetch
	request, err := getRequest(ctx, strings.TrimRight(base, "/")+"/"+source.ID)
	if err != nil || request.URL.Host == "" {
		return none, invalidRequest("invalid model catalog endpoint")
	}
	if err := CheckEndpoint(request.URL); err != nil {
		return none, err
	}
	request.Header.Set("User-Agent", "spore/"+version)
	if !validETag(etag) {
		etag = ""
	} else {
		request.Header.Set("If-None-Match", etag)
	}
	response, err := boundedClient(10*time.Second, catalogRedirect).Do(request)
	if err != nil {
		return none, requestFailure(ctx, err)
	}
	defer closeResponse(response.Body, &failure, ProviderError("model catalog could not be read"))
	if response.StatusCode == http.StatusNotModified && etag != "" {
		return CatalogFetch{NotModified: true}, nil
	}
	if response.StatusCode < 200 || response.StatusCode > 299 {
		return none, ProviderError("model catalog request was rejected: " + responseError(response))
	}
	body, err := readBounded(ctx, response, maxCatalogBytes)
	switch err {
	case nil:
	case errBodyTooLarge:
		return none, ProviderError("model catalog is too large")
	case errBodyRead:
		return none, ProviderError("model catalog could not be read")
	default:
		return none, err
	}
	out := CatalogFetch{}
	if tag := response.Header.Get("etag"); validETag(tag) {
		out.ETag = tag
	}
	out.Models, err = ParseCatalog(source, body)
	return out, err
}
