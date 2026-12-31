package harness

// Bounded hosted-search fallback. Transport, protocol and content failures fall
// through to the next provider. A cancellation or a host refusal stops.

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	searchRequestBytes    = 16_384
	maxSearchResults      = 5
	maxSearchEntryText    = 2_000
	maxSearchTitle        = 512
	maxSearchURL          = 2_048
	maxSearchReason       = 240
	maxSearchEvents       = 64
	searchTimeout         = 15 * time.Second
	searchStageTimeout    = 6 * time.Second
	searchCleanupTimeout  = time.Second
	searchProtocolVersion = "2025-03-26"
)

// hostedSearch is one hosted MCP search service.
type hostedSearch struct {
	label, endpoint, tool, header, prefix string
	arguments                             func(query string) map[string]any
}

var parallelSearch = hostedSearch{"Parallel hosted MCP", "https://search.parallel.ai/mcp", "web_search", "Authorization", "Bearer ",
	// One search query is valid; Parallel recommends two or three.
	func(query string) map[string]any {
		return map[string]any{"objective": query, "search_queries": []string{query}}
	}}

var exaSearch = hostedSearch{"Exa hosted MCP", "https://mcp.exa.ai/mcp", "web_search_exa", "X-Api-Key", "",
	// The Exa schema requires both fields.
	func(query string) map[string]any { return map[string]any{"query": query, "objective": query} }}

type searchProvider struct {
	label  string
	search func(context.Context) (map[string]any, error)
}

// searchKey reads an optional host key. An empty variable keeps the anonymous
// path. No model account and no worker environment is read.
func searchKey(name, provider string) (*models.Secret, error) {
	value, ok := os.LookupEnv(name)
	if ok && !utf8.ValidString(value) {
		return nil, questionDenied(provider + " search credential is not valid UTF-8")
	}
	if !ok || strings.TrimSpace(value) == "" {
		return nil, nil
	}
	secret, err := models.ResolveKey(nil, &value, nil)
	if err != nil {
		return nil, questionDenied(provider + " search credential is invalid")
	}
	return &secret, nil
}

func (h hostedSearch) authorization(secret *models.Secret) (http.Header, error) {
	headers := http.Header{}
	if secret == nil {
		return headers, nil
	}
	value := h.prefix + secret.Expose()
	if len(value) > 4096 {
		return nil, questionDenied("search credential is too long")
	}
	if strings.ContainsFunc(value, func(r rune) bool { return r != '\t' && unicode.IsControl(r) }) {
		return nil, questionDenied("search credential cannot be used as an HTTP header")
	}
	headers.Set(h.header, value)
	return headers, nil
}

func searchWeb(ctx context.Context, dial webDialer, query string) (map[string]any, error) {
	parallel, err := searchKey("PARALLEL_API_KEY", "Parallel")
	if err != nil {
		return nil, err
	}
	exa, err := searchKey("EXA_API_KEY", "Exa")
	if err != nil {
		return nil, err
	}
	hosted := func(service hostedSearch, secret *models.Secret) searchProvider {
		return searchProvider{service.label, func(ctx context.Context) (map[string]any, error) {
			value, err := service.search(ctx, dial, secret, query)
			return value, searchError(service.label, err)
		}}
	}
	return runSearchChain(ctx, []searchProvider{
		hosted(parallelSearch, parallel),
		// The model adapters expose no search request. Do not invent one.
		{"provider-native search", func(context.Context) (map[string]any, error) {
			return nil, errors.New("provider-native search is unavailable because this build does not expose a provider search primitive")
		}},
		hosted(exaSearch, exa),
		{"English Wikipedia", func(ctx context.Context) (map[string]any, error) {
			value, err := searchWikipedia(ctx, dial, query)
			return value, searchError("English Wikipedia", err)
		}},
	})
}

// searchError names the provider of a failure and keeps the kind of the error.
func searchError(label string, err error) error {
	if err == nil {
		return nil
	}
	return fmt.Errorf("%s: %w", label, err)
}

// boundedText drops control characters and keeps at most limit characters.
func boundedText(value string, limit int) string {
	value = strings.Map(func(r rune) rune {
		if unicode.IsControl(r) {
			return -1
		}
		return r
	}, value)
	value, _ = takeRunes(value, limit)
	return value
}

type searchAttempt struct {
	Error    string `json:"error"`
	Provider string `json:"provider"`
}

func runSearchChain(ctx context.Context, providers []searchProvider) (map[string]any, error) {
	attempts := []searchAttempt{}
	for _, provider := range providers {
		if ctx.Err() != nil {
			return nil, sandbox.ErrCancelled
		}
		stage, cancel := context.WithTimeout(ctx, searchStageTimeout)
		value, err := provider.search(stage)
		expired := stage.Err() != nil
		cancel()
		switch {
		case ctx.Err() != nil:
			return nil, sandbox.ErrCancelled
		case err == nil:
			value["attempts"] = attempts
			return value, nil
		case expired:
			attempts = append(attempts, searchAttempt{"provider deadline exceeded", provider.label})
		case terminalWebError(err):
			return nil, err
		default:
			attempts = append(attempts, searchAttempt{boundedText(err.Error(), maxSearchReason), provider.label})
		}
	}
	reasons := make([]string, len(attempts))
	for i, attempt := range attempts {
		reasons[i] = attempt.Provider + ": " + attempt.Error
	}
	return nil, webFailed("all web search providers failed: " + strings.Join(reasons, "; "))
}

type mcpReply struct{ contentType, body, session string }

func postMCP(ctx context.Context, transport http.RoundTripper, endpoint string, payload map[string]any,
	credentials http.Header, session, version string, expectBody bool, label string) (mcpReply, error) {
	var none mcpReply
	payload["jsonrpc"] = "2.0"
	body := mustJSON(payload)
	if len(body) > searchRequestBytes {
		return none, webFailed("hosted MCP request exceeds the byte limit")
	}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(body))
	if err != nil {
		return none, webFailed("invalid search provider configuration")
	}
	request.Header = credentials.Clone()
	request.Header.Set("Accept", "application/json, text/event-stream")
	request.Header.Set("Content-Type", "application/json")
	if session != "" {
		request.Header.Set("Mcp-Session-Id", session)
	}
	if version != "" {
		request.Header.Set("Mcp-Protocol-Version", version)
	}
	response, err := roundTrip(transport, request, label+" request")
	if err != nil {
		return none, err
	}
	defer cleanup.Close(response.Body)
	var reply mcpReply
	if values := response.Header.Values("Mcp-Session-Id"); len(values) > 0 {
		reply.session = values[0]
		if reply.session == "" || len(reply.session) > 256 ||
			strings.ContainsFunc(reply.session, func(r rune) bool { return r <= ' ' || r > '~' }) {
			return none, webFailed(label + " returned an invalid session identity")
		}
	}
	if response.StatusCode < 200 || response.StatusCode > 299 {
		return none, webFailed(label + " returned HTTP " + strconv.Itoa(response.StatusCode))
	}
	if expectBody {
		reply.contentType, reply.body, err = readWebBody(response, "application/json", "text/event-stream")
		if err != nil {
			return none, err
		}
	}
	return reply, nil
}

// sseMessages returns the JSON data of each event. [DONE] and data that is not
// JSON are dropped.
func sseMessages(body, label string) ([]jsontext.Value, error) {
	var messages []jsontext.Value
	var data []string
	events := 0
	lines := strings.Split(body, "\n")
	// The extra empty line ends an unterminated event.
	for _, line := range append(lines, "") {
		line = strings.TrimSuffix(line, "\r")
		if value, ok := strings.CutPrefix(line, "data:"); ok {
			value = strings.TrimPrefix(value, " ")
			if len(data) > 0 || value != "" {
				data = append(data, value)
			}
		} else if line == "" && len(data) > 0 {
			if events++; events > maxSearchEvents {
				return nil, webFailed(label + " returned too many SSE events")
			}
			if event := jsontext.Value(strings.Join(data, "\n")); event.IsValid() {
				messages = append(messages, event)
			}
			data = nil
		}
	}
	return messages, nil
}

// parseMCPResponse returns the result of the JSON-RPC response with this id.
func parseMCPResponse(contentType, body string, id int, label string) (jsontext.Value, error) {
	var messages []jsontext.Value
	switch mediaType(contentType) {
	case "application/json":
		value := jsontext.Value(body)
		if !value.IsValid() {
			return nil, webFailed(label + " returned invalid JSON")
		}
		if value.Kind() != '[' {
			messages = []jsontext.Value{value}
		} else if json.Unmarshal(value, &messages) != nil {
			return nil, webFailed(label + " returned invalid JSON")
		}
	case "text/event-stream":
		var err error
		if messages, err = sseMessages(body, label); err != nil {
			return nil, err
		}
	default:
		return nil, webFailed(label + " returned an unsupported content type")
	}
	for _, message := range messages {
		object := members(message)
		if strings.TrimSpace(string(object["id"])) != strconv.Itoa(id) {
			continue
		}
		if version, _ := stringMember(object, "jsonrpc"); version != "2.0" {
			return nil, webFailed(label + " returned an invalid JSON-RPC version")
		}
		code := strings.TrimSpace(string(members(object["error"])["code"]))
		if _, err := strconv.ParseInt(code, 10, 64); err == nil {
			return nil, webFailed(label + " returned JSON-RPC error code " + code)
		}
		result, ok := object["result"]
		if !ok {
			return nil, webFailed(label + " returned no JSON-RPC result")
		}
		return result, nil
	}
	return nil, webFailed(label + " returned no matching JSON-RPC response")
}

func (h hostedSearch) search(ctx context.Context, dial webDialer, secret *models.Secret, query string) (map[string]any, error) {
	endpoint, err := admitURL(h.endpoint)
	if err != nil {
		return nil, err
	}
	transport, err := dial(ctx, endpoint)
	if err != nil {
		return nil, err
	}
	defer closeTransport(transport)
	return h.exchange(ctx, transport, endpoint.String(), secret, query)
}

// exchange runs initialize, the initialized notification and one tool call, and
// then ends the session.
func (h hostedSearch) exchange(ctx context.Context, transport http.RoundTripper, endpoint string, secret *models.Secret, query string) (map[string]any, error) {
	credentials, err := h.authorization(secret)
	if err != nil {
		return nil, err
	}
	first, err := postMCP(ctx, transport, endpoint, map[string]any{"id": 1, "method": "initialize", "params": map[string]any{
		"protocolVersion": searchProtocolVersion, "capabilities": map[string]any{},
		"clientInfo": map[string]any{"name": "spore-web-search", "version": "0.1"},
	}}, credentials, "", "", true, h.label)
	if err != nil {
		return nil, err
	}
	version := ""
	if first.session != "" {
		// Best effort. A failure cannot change the search result.
		defer func() {
			h.endSession(ctx, transport, endpoint, credentials, first.session, version)
		}()
	}
	initialized, err := parseMCPResponse(first.contentType, first.body, 1, h.label)
	if err != nil {
		return nil, err
	}
	negotiated, _ := stringMember(members(initialized), "protocolVersion")
	if negotiated == "" || len(negotiated) > 32 || strings.ContainsFunc(negotiated, func(r rune) bool {
		return r > unicode.MaxASCII || !unicode.IsLetter(r) && !unicode.IsDigit(r) && !strings.ContainsRune("-. ", r)
	}) {
		return nil, webFailed(h.label + " returned an invalid protocol version")
	}
	version = negotiated
	if _, err := postMCP(ctx, transport, endpoint, map[string]any{"method": "notifications/initialized"},
		credentials, first.session, version, false, h.label); err != nil {
		return nil, err
	}
	reply, err := postMCP(ctx, transport, endpoint, map[string]any{"id": 2, "method": "tools/call", "params": map[string]any{
		"name": h.tool, "arguments": h.arguments(query),
	}}, credentials, first.session, version, true, h.label)
	if err != nil {
		return nil, err
	}
	result, err := parseMCPResponse(reply.contentType, reply.body, 2, h.label)
	if err != nil {
		return nil, err
	}
	return h.normalize(result, secret)
}

func (h hostedSearch) endSession(ctx context.Context, transport http.RoundTripper, endpoint string, credentials http.Header, session, version string) {
	ctx, cancel := context.WithTimeout(ctx, searchCleanupTimeout)
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, http.MethodDelete, endpoint, nil)
	if err != nil {
		return
	}
	request.Header = credentials.Clone()
	request.Header.Set("Mcp-Session-Id", session)
	if version != "" {
		request.Header.Set("Mcp-Protocol-Version", version)
	}
	if response, err := roundTrip(transport, request, h.label+" cleanup"); err == nil {
		cleanup.Close(response.Body)
	}
}

func redactKey(value string, secret *models.Secret) string {
	if secret == nil || secret.Expose() == "" {
		return value
	}
	return strings.ReplaceAll(value, secret.Expose(), "[REDACTED]")
}

type searchEntry struct {
	Snippet   string `json:"snippet"`
	SourceURL string `json:"source_url"`
	Title     string `json:"title"`
}

type searchResults struct {
	hosted  hostedSearch
	secret  *models.Secret
	entries []searchEntry
}

func (r *searchResults) add(title, source, snippet string) {
	if source == "" || r.secret != nil && strings.Contains(source, r.secret.Expose()) {
		source = r.hosted.endpoint
	}
	r.entries = append(r.entries, searchEntry{
		Snippet:   boundedText(redactKey(snippet, r.secret), maxSearchEntryText),
		SourceURL: source,
		Title:     boundedText(redactKey(title, r.secret), maxSearchTitle),
	})
}

func (r *searchResults) extract(value any, depth int) {
	if len(r.entries) >= maxSearchResults || depth > 3 {
		return
	}
	switch value := value.(type) {
	case []any:
		for _, item := range value {
			r.extract(item, depth+1)
		}
	case map[string]any:
		for _, key := range []string{"results", "search_results", "sources", "citations", "data"} {
			if inner, ok := value[key]; ok {
				r.extract(inner, depth+1)
				if len(r.entries) >= maxSearchResults {
					return
				}
			}
		}
		r.object(value)
	case string:
		if strings.TrimSpace(value) != "" {
			r.add(r.hosted.label, "", value)
		}
	}
}

// object adds one entry for an object that names a source or carries text.
func (r *searchResults) object(object map[string]any) {
	if !slices.ContainsFunc([]string{"url", "link", "source_url", "source", "text", "snippet"}, func(key string) bool {
		_, ok := object[key]
		return ok
	}) {
		return
	}
	first := func(keys ...string) (string, bool) {
		for _, key := range keys {
			if text, ok := object[key].(string); ok {
				return text, true
			}
		}
		return "", false
	}
	source, hasSource := first("url", "link", "source_url", "source")
	title, hasTitle := first("title", "name")
	snippet, hasSnippet := joinedText(object, "snippet", "text", "excerpt", "description")
	if !hasSource && !hasSnippet {
		return
	}
	if !strings.HasPrefix(source, "https://") && !strings.HasPrefix(source, "http://") || len(source) > maxSearchURL {
		source = ""
	}
	if !hasTitle {
		title = r.hosted.label
	}
	r.add(title, source, snippet)
}

func joinedText(object map[string]any, keys ...string) (string, bool) {
	for _, key := range keys {
		switch value := object[key].(type) {
		case string:
			if strings.TrimSpace(value) != "" {
				return value, true
			}
		case []any:
			var parts []string
			for _, item := range value {
				if text, ok := item.(string); ok && strings.TrimSpace(text) != "" {
					parts = append(parts, text)
				}
			}
			if len(parts) > 0 {
				return strings.Join(parts, "\n"), true
			}
		}
	}
	return "", false
}

// normalize turns an MCP tool result into bounded, redacted, source-linked data.
func (h hostedSearch) normalize(result jsontext.Value, secret *models.Secret) (map[string]any, error) {
	object := members(result)
	if object == nil {
		return nil, webFailed(h.label + " returned an invalid tool result")
	}
	if flag, ok := object["isError"]; ok {
		switch flag.Kind() {
		case 'f':
		case 't':
			return nil, webFailed(h.label + " reported a search error")
		default:
			return nil, webFailed(h.label + " returned a non-boolean isError")
		}
	}
	var chunks []string
	var content []jsontext.Value
	if raw := object["content"]; raw.Kind() == '[' && json.Unmarshal(raw, &content) == nil {
		if len(content) > 64 {
			return nil, webFailed(h.label + " returned too many content items")
		}
		for _, item := range content {
			fields := members(item)
			kind, _ := stringMember(fields, "type")
			if text, ok := stringMember(fields, "text"); ok && kind == "text" && strings.TrimSpace(text) != "" {
				chunks = append(chunks, text)
			}
		}
	}
	structured := object["structuredContent"]
	if structured.Kind() == 'n' {
		structured = nil
	}
	joined := strings.Join(chunks, "\n\n")
	if len(chunks) == 0 && structured != nil {
		compacted := structured.Clone()
		if err := compacted.Compact(); err != nil {
			return nil, webFailed(err.Error())
		}
		joined = string(compacted)
	}
	if strings.TrimSpace(joined) == "" {
		return nil, webFailed(h.label + " returned no search content")
	}
	results := &searchResults{hosted: h, secret: secret}
	extract := func(data []byte) {
		var value any
		if json.Unmarshal(data, &value) == nil {
			results.extract(value, 0)
		}
	}
	if structured != nil {
		extract(structured)
	}
	for _, chunk := range chunks {
		if len(results.entries) < maxSearchResults {
			extract([]byte(chunk))
		}
	}
	if len(results.entries) == 0 {
		for _, chunk := range chunks[:min(len(chunks), maxSearchResults)] {
			results.add(h.label, "", chunk)
		}
	}
	text, truncated := takeRunes(redactKey(joined, secret), maxWebText)
	if results.entries == nil {
		results.entries = []searchEntry{}
	}
	return map[string]any{"provider": h.label, "source_url": h.endpoint, "untrusted_remote_data": true,
		"truncated": truncated, "text": text, "results": results.entries}, nil
}

// pathSegment encodes one path segment as the WHATWG URL standard does.
func pathSegment(text string) string {
	var out strings.Builder
	for _, b := range []byte(text) {
		if b <= ' ' || b >= 0x7f || strings.IndexByte("\"#<>?`{}^/%", b) >= 0 {
			out.WriteByte('%')
			out.WriteString(strings.ToUpper(strconv.FormatUint(uint64(b)|0x100, 16)[1:]))
		} else {
			out.WriteByte(b)
		}
	}
	return out.String()
}

func searchWikipedia(ctx context.Context, dial webDialer, query string) (map[string]any, error) {
	page, err := fetchPage(ctx, dial, "https://en.wikipedia.org/w/api.php?action=query&list=search&srsearch="+
		url.QueryEscape(query)+"&srlimit=5&format=json")
	if err != nil {
		return nil, err
	}
	return wikipediaResults(page)
}

func wikipediaResults(page webPage) (map[string]any, error) {
	if page.Truncated {
		return nil, webFailed("search provider response exceeded parse budget")
	}
	if !jsontext.Value(page.Text).IsValid() {
		return nil, webFailed("invalid search provider JSON")
	}
	search := members(members(jsontext.Value(page.Text))["query"])["search"]
	var entries []jsontext.Value
	if search.Kind() != '[' || json.Unmarshal(search, &entries) != nil {
		return nil, webFailed("search provider returned no search result envelope")
	}
	results := []searchEntry{}
	for _, entry := range entries[:min(len(entries), maxSearchResults)] {
		fields := members(entry)
		title, ok := stringMember(fields, "title")
		if !ok || len(title) > maxSearchTitle {
			return nil, webFailed("invalid search result title")
		}
		snippet, _ := stringMember(fields, "snippet")
		snippet, _ = takeRunes(snippet, maxSearchEntryText)
		results = append(results, searchEntry{snippet, "https://en.wikipedia.org/wiki/" + pathSegment(title), title})
	}
	return map[string]any{"provider": "English Wikipedia", "source_url": page.SourceURL,
		"untrusted_remote_data": true, "results": results}, nil
}
