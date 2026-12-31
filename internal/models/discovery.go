package models

// Bounded provider model lists. A discovered identity is data, not authority.

import (
	"context"
	"net/url"
	"slices"
	"strings"
	"time"
)

// Model list limits.
const (
	MaxModels              = 512
	maxModelListBytes      = 256 << 10
	maxReasoningEfforts    = 7
	maxReasoningFieldChars = 64
)

// RemoteModel is one model that a provider lists.
type RemoteModel struct {
	ID      string  `json:"id"`
	Created *uint64 `json:"created"`
	// ContextTokens and OutputTokens are set only for plausible values.
	ContextTokens *uint `json:"context_tokens" wire:"default"`
	OutputTokens  *uint `json:"output_tokens" wire:"default"`
	// SupportsImages is set only when the endpoint lists input modalities.
	SupportsImages *bool `json:"supports_images" wire:"default"`
	// ReasoningEfforts is set only for reasoning models. An empty list means
	// reasoning without an effort ladder.
	ReasoningEfforts *[]string `json:"reasoning_efforts" wire:"default"`
	ReasoningField   *string   `json:"reasoning_field" wire:"default"`
}

// PublishesModelList reports whether a route has a model list. Subscription
// routes do not.
func PublishesModelList(kind Kind) bool {
	_, compatible := kind.Endpoint()
	return compatible || kind == OpenAI || kind == Anthropic || kind == OpenCode || kind == OpenCodeGo
}

// modelListURL derives the model list endpoint from a request endpoint.
func modelListURL(kind Kind, endpoint string) (*url.URL, error) {
	_, compatible := kind.Endpoint()
	raw := endpoint
	if endpoint == "" {
		if compatible {
			return nil, invalidRequest("OpenAI-compatible endpoint is required")
		}
		switch kind {
		case Anthropic:
			raw = "https://api.anthropic.com/v1/models"
		case OpenCode:
			raw = "https://opencode.ai/inference/v1/models"
		case OpenCodeGo:
			raw = "https://opencode.ai/inference/go/v1/models"
		default:
			raw = "https://api.openai.com/v1/models"
		}
	}
	target, err := url.Parse(raw)
	if err != nil || target.Scheme == "" || target.Host == "" {
		return nil, invalidRequest("invalid provider endpoint")
	}
	if endpoint != "" {
		segments := slices.DeleteFunc(strings.Split(trimmedPath(target), "/"), func(s string) bool { return s == "" })
		if n := len(segments); n > 0 && (segments[n-1] == "completions" || segments[n-1] == "responses" || segments[n-1] == "messages") {
			segments = segments[:n-1]
			if n > 1 && segments[n-2] == "chat" {
				segments = segments[:n-2]
			}
		}
		if compatible && len(segments) == 0 {
			segments = []string{"v1"}
		}
		target.RawPath = "/" + strings.Join(segments, "/") + "/models"
		if target.Path, err = url.PathUnescape(target.RawPath); err != nil {
			return nil, invalidRequest("invalid provider endpoint")
		}
	}
	return target, CheckEndpoint(target)
}

func plausibleTokens(v value) *uint {
	n, ok := v.uint()
	if !ok || n < MinLimitTokens || n > MaxLimitTokens {
		return nil
	}
	tokens := uint(n)
	return &tokens
}

func imageSupport(entry value) *bool {
	modalities, ok := entry.get("architecture", "input_modalities").array()
	if !ok || len(modalities) == 0 || slices.ContainsFunc(modalities, func(v value) bool { return v.text() == "" }) {
		return nil
	}
	supported := slices.ContainsFunc(modalities, func(v value) bool { return v.text() == "image" })
	return &supported
}

// knownEfforts keeps known levels without repeats, up to limit.
func knownEfforts(values []value, limit int) []string {
	efforts := []string{}
	for _, v := range values {
		if len(efforts) == limit {
			break
		}
		if effort, ok := v.str(); ok && slices.Contains(effortNames, effort) && !slices.Contains(efforts, effort) {
			efforts = append(efforts, effort)
		}
	}
	return efforts
}

func reasoningEfforts(entry value, kind Kind) *[]string {
	if _, compatible := kind.Endpoint(); compatible && entry.has("supported_reasoning_efforts") {
		values, ok := entry.get("supported_reasoning_efforts").array()
		if efforts := knownEfforts(values, len(values)+1); ok && len(efforts) > 0 {
			return &efforts
		}
		return nil
	}
	reasoning := entry.get("capabilities", "reasoning")
	if reasoning.get("supported").x != true {
		return nil
	}
	efforts := knownEfforts(reasoning.get("effort").items(), maxReasoningEfforts)
	return &efforts
}

func reasoningField(entry value) *string {
	field, ok := entry.get("api", "chat-completions", "compatibility", "reasoning_field").str()
	unsafe := strings.ContainsFunc(field, func(r rune) bool {
		return (r < 'a' || r > 'z') && (r < 'A' || r > 'Z') && (r < '0' || r > '9') && r != '_' && r != '-' && r != '.'
	})
	if !ok || field == "" || len(field) > maxReasoningFieldChars || unsafe {
		return nil
	}
	return &field
}

func parseModelList(body []byte, kind Kind) ([]RemoteModel, error) {
	v, err := parseValue(body)
	if err != nil {
		return nil, ProviderError("provider model list is not valid JSON")
	}
	data, ok := v.get("data").array()
	if !ok {
		return nil, ProviderError("provider model list has an unexpected shape")
	}
	if len(data) > MaxModels {
		return nil, ProviderError("provider model list is too large")
	}
	var models []RemoteModel
	seen := map[string]bool{}
	for _, entry := range data {
		id, ok := entry.get("id").str()
		if !ok || !ValidModelID(id) || seen[id] {
			continue
		}
		seen[id] = true
		model := RemoteModel{
			ID:               id,
			ContextTokens:    plausibleTokens(entry.get("limit", "context")),
			OutputTokens:     plausibleTokens(entry.get("limit", "output")),
			SupportsImages:   imageSupport(entry),
			ReasoningEfforts: reasoningEfforts(entry, kind),
			ReasoningField:   reasoningField(entry),
		}
		for _, name := range []string{"created_at", "created"} {
			if created, ok := entry.get(name).uint(); ok {
				model.Created = &created
				break
			}
		}
		models = append(models, model)
	}
	if len(models) == 0 {
		return nil, ProviderError("provider model list contained no usable identity")
	}
	return models, nil
}

// FetchModels reads the model list of a route.
func FetchModels(ctx context.Context, kind Kind, token Secret, endpoint string) (models []RemoteModel, failure error) {
	if !PublishesModelList(kind) {
		return nil, invalidRequest(NoModelList)
	}
	target, err := modelListURL(kind, endpoint)
	if err != nil {
		return nil, err
	}
	request, err := getRequest(ctx, target.String())
	if err != nil {
		return nil, requestFailure(ctx, err)
	}
	_, compatible := kind.Endpoint()
	switch {
	case kind == Anthropic:
		request.Header.Set("x-api-key", token.Expose())
		request.Header.Set("anthropic-version", "2023-06-01")
	case !compatible || token.Expose() != "":
		request.Header.Set("Authorization", "Bearer "+token.Expose())
	}
	response, err := boundedClient(20*time.Second, nil).Do(request)
	if err != nil {
		return nil, requestFailure(ctx, err)
	}
	defer closeResponse(response.Body, &failure, ProviderError("provider model list could not be read"))
	if response.StatusCode < 200 || response.StatusCode > 299 {
		return nil, ProviderError("provider model list request was rejected: " + responseError(response, token))
	}
	body, err := readBounded(ctx, response, maxModelListBytes)
	switch err {
	case nil:
		return parseModelList(body, kind)
	case errBodyTooLarge:
		return nil, ProviderError("provider model list is too large")
	case errBodyRead:
		return nil, ProviderError("provider model list could not be read")
	}
	return nil, err
}
