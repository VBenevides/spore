package models

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const (
	maxReasoningBytes = 1 << 20
	maxStreamBytes    = 16 << 20
	maxEventBytes     = 1 << 20
	requestTimeout    = 30 * time.Minute
	streamIdleTimeout = 2 * time.Minute
	// Command Code answers 403 to a client older than 0.18.10.
	commandCodeClientVersion = "1.96.2"
)

// Only these headers help to diagnose latency, retries, or rate limits.
// Authentication and cookie headers are never captured.
var diagnosticHeaders = []string{"retry-after", "x-request-id", "request-id", "x-amzn-requestid", "cf-ray",
	"server-timing", "openai-processing-ms", "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests",
	"x-ratelimit-reset-requests", "x-ratelimit-limit-tokens", "x-ratelimit-remaining-tokens",
	"x-ratelimit-reset-tokens", "date"}

// One client for the process, so that requests reuse connections. The system
// certificate roots apply. A host without them gets a transport failure.
var httpClient = sync.OnceValue(func() *http.Client {
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.DialContext = (&net.Dialer{Timeout: 15 * time.Second, KeepAlive: 30 * time.Second}).DialContext
	transport.DisableCompression = true
	return &http.Client{
		Transport:     transport,
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}
})

// CacheRoute holds the cache routing key that providers of one conversation
// share.
type CacheRoute struct {
	once sync.Once
	key  string
}

type conversationKey struct{}

// WithConversation names the conversation of the model requests under ctx.
func WithConversation(ctx context.Context, id string) context.Context {
	return context.WithValue(ctx, conversationKey{}, id)
}

// HTTPProvider streams replies from one provider route. Set the exported fields
// before the first request.
type HTTPProvider struct {
	kind      Kind
	model     ModelInfo
	token     Secret
	endpoint  *url.URL
	accountID string
	responses bool
	retries   int
	reasoning *ReasoningEffort
	plan      *ReasoningPlan

	// OrgID is the identity for providers that route by organization.
	OrgID string
	// NoReasoningReplay keeps earlier reasoning out of requests.
	NoReasoningReplay bool
	// PiCompatibility selects Pi Chat Completions formatting.
	PiCompatibility bool
	CacheRouting    *CacheRoute

	idleTimeout time.Duration
}

// CheckEndpoint requires HTTPS, except for loopback, and refuses credentials
// and query parameters.
func CheckEndpoint(endpoint *url.URL) error {
	host := endpoint.Hostname()
	ip := net.ParseIP(host)
	local := strings.EqualFold(host, "localhost") || ip != nil && ip.IsLoopback()
	if endpoint.Scheme != "https" && (endpoint.Scheme != "http" || !local) {
		return invalidRequest("provider endpoint requires HTTPS; HTTP is permitted only for explicit loopback endpoints")
	}
	if endpoint.User != nil || endpoint.RawQuery != "" || endpoint.ForceQuery {
		return invalidRequest("endpoint credentials and query parameters are not allowed")
	}
	return nil
}

func explicitPath(endpoint string) string {
	parsed, err := url.Parse(endpoint)
	if endpoint == "" || err != nil {
		return ""
	}
	return trimmedPath(parsed)
}

// usesResponses reports whether the route uses the OpenAI Responses format.
func usesResponses(kind Kind, model, endpoint string) bool {
	path := explicitPath(endpoint)
	limits, known := ModelLimits(kind, model)
	return kind == Codex || kind == OpenAI && !strings.HasSuffix(path, "/chat/completions") &&
		(strings.HasSuffix(path, "/responses") || known && limits.API == "openai-responses")
}

func routeSupportsImages(kind Kind, responses bool) bool {
	_, compatible := kind.Endpoint()
	if compatible || kind == OpenAI || kind == OpenCode || kind == OpenCodeGo {
		return !responses
	}
	return true
}

func resolveEndpoint(kind Kind, raw string, explicitResponses bool) (*url.URL, error) {
	endpoint, err := url.Parse(raw)
	if err != nil || endpoint.Scheme == "" || endpoint.Host == "" {
		return nil, invalidRequest("invalid provider endpoint")
	}
	if _, compatible := kind.Endpoint(); compatible {
		if path := trimmedPath(endpoint); !strings.HasSuffix(path, "/chat/completions") {
			if path == "" {
				path = "/v1"
			}
			endpoint.RawPath = path + "/chat/completions"
			if endpoint.Path, err = url.PathUnescape(endpoint.RawPath); err != nil {
				return nil, invalidRequest("invalid provider endpoint")
			}
		}
	}
	if err := CheckEndpoint(endpoint); err != nil {
		return nil, err
	}
	if (kind == OpenCode || kind == OpenCodeGo) && (explicitResponses || strings.HasSuffix(endpoint.EscapedPath(), "/messages")) {
		return nil, invalidRequest("OpenCode routes use Chat Completions, not Responses or Messages")
	}
	return endpoint, nil
}

// NewHTTPProvider returns the provider of a route. An empty endpoint selects the
// route default. accountID applies to Codex.
func NewHTTPProvider(kind Kind, model string, token Secret, endpoint, accountID string) (*HTTPProvider, error) {
	responses := usesResponses(kind, model, endpoint)
	explicitResponses := strings.HasSuffix(explicitPath(endpoint), "/responses")
	target := endpoint
	if _, compatible := kind.Endpoint(); compatible {
		if endpoint == "" {
			return nil, invalidRequest("OpenAI-compatible endpoint is required")
		}
	} else if endpoint == "" {
		target = map[Kind]string{
			OpenAI:         "https://api.openai.com/v1/chat/completions",
			Anthropic:      "https://api.anthropic.com/v1/messages",
			Claude:         "https://api.anthropic.com/v1/messages",
			Codex:          "https://chatgpt.com/backend-api/codex/responses",
			OpenCode:       "https://opencode.ai/inference/openai/v1/chat/completions",
			OpenCodeGo:     "https://opencode.ai/inference/go/openai/v1/chat/completions",
			CommandCode:    "https://api.commandcode.ai/provider/v1/chat/completions",
			CommandCodeSub: "https://api.commandcode.ai/v1/generate",
		}[kind]
		if kind == OpenAI && responses {
			target = "https://api.openai.com/v1/responses"
		}
	}
	resolved, err := resolveEndpoint(kind, target, explicitResponses)
	if err != nil {
		return nil, err
	}
	p := &HTTPProvider{
		kind: kind, model: ModelInfo{ID: model, ContextTokens: 128_000, OutputTokens: 4096, Tools: true},
		token: token, endpoint: resolved, accountID: accountID, responses: responses,
		CacheRouting: &CacheRoute{}, idleTimeout: streamIdleTimeout,
	}
	if entry, ok := FindModel(kind, model); ok {
		p.model.ContextTokens, p.model.OutputTokens = entry.ContextTokens, entry.OutputTokens
		if plan, ok := PlanFromCatalog(kind, entry, responses); ok {
			p.plan = &plan
		}
	}
	return p, nil
}

// Model implements Provider.
func (p *HTTPProvider) Model() ModelInfo { return p.model }

// SupportsImages implements Provider.
func (p *HTTPProvider) SupportsImages() bool { return routeSupportsImages(p.kind, p.responses) }

// ReasoningLevels lists the levels of the route.
func (p *HTTPProvider) ReasoningLevels() []ReasoningEffort {
	if p.plan == nil {
		return nil
	}
	return p.plan.Supported
}

// SetReasoningPlan replaces the catalog plan with a discovery plan. A nil plan
// removes reasoning.
func (p *HTTPProvider) SetReasoningPlan(plan *ReasoningPlan) { p.plan = plan }

// SetReasoning selects a level. A nil level selects the provider default.
func (p *HTTPProvider) SetReasoning(effort *ReasoningEffort) error {
	if effort != nil && !slices.Contains(p.ReasoningLevels(), *effort) {
		supported := ""
		if p.plan != nil {
			supported = p.plan.SupportedText()
		}
		return invalidRequest(fmt.Sprintf("reasoning effort %s is unsupported for this model; supported: %s", *effort, supported))
	}
	p.reasoning = effort
	return nil
}

// WithoutReasoning implements Provider. A thinking budget can consume the output
// of a compaction summary, so summaries use this copy.
func (p *HTTPProvider) WithoutReasoning() Provider {
	copied := *p
	off := EffortNone
	copied.reasoning = &off
	return &copied
}

// SetRetries sets the retry budget.
func (p *HTTPProvider) SetRetries(retries int) error {
	if retries < 0 || retries > 2 {
		return invalidRequest("provider retries must be between 0 and 2")
	}
	p.retries = retries
	return nil
}

// SetLimits overrides the model limits.
func (p *HTTPProvider) SetLimits(contextTokens, outputTokens uint) error {
	if outputTokens == 0 || contextTokens <= outputTokens {
		return invalidRequest("invalid model limits")
	}
	p.model.ContextTokens, p.model.OutputTokens = contextTokens, outputTokens
	return nil
}

func safeHeaderValue(text string) bool {
	return text != "" && len(text) <= 256 && !strings.ContainsFunc(text, func(r rune) bool { return r <= ' ' || r > '~' })
}

// authorize adds the credential and the headers of the route.
func (p *HTTPProvider) authorize(header http.Header, request Request) error {
	bearer := func() { header.Set("Authorization", "Bearer "+p.token.Expose()) }
	_, compatible := p.kind.Endpoint()
	switch {
	case p.kind.IsCommandCode():
		bearer()
		header.Set("User-Agent", "spore")
		header.Set("x-command-code-version", commandCodeClientVersion)
	case compatible:
		if p.token.Expose() != "" {
			bearer()
		}
	case p.kind == OpenAI || p.kind == OpenCode:
		bearer()
	case p.kind == OpenCodeGo:
		bearer()
		header.Set("x-opencode-client", "spore")
		header.Set("x-opencode-session", p.sessionID(request))
		if safeHeaderValue(p.OrgID) {
			header.Set("x-org-id", p.OrgID)
		}
	case p.kind == Codex:
		if p.accountID == "" {
			return invalidRequest("Codex subscription needs an account id")
		}
		bearer()
		header.Set("chatgpt-account-id", p.accountID)
		header.Set("OpenAI-Beta", "responses=experimental")
		header.Set("originator", "pi")
		header.Set("session_id", p.cacheRoutingKey(request))
	case p.kind == Anthropic:
		header.Set("x-api-key", p.token.Expose())
		header.Set("anthropic-version", "2023-06-01")
	case p.kind == Claude:
		bearer()
		header.Set("anthropic-version", "2023-06-01")
		header.Set("anthropic-beta", "claude-code-20250219,oauth-2025-04-20")
		header.Set("User-Agent", "claude-cli/2.1.322 (external, cli)")
		header.Set("x-app", "cli")
		header.Set("anthropic-dangerous-direct-browser-access", "true")
	}
	return nil
}

// exchange is one request in progress. It bounds each wait, not the duration of
// active output.
type exchange struct {
	parent context.Context
	ctx    context.Context
	cancel context.CancelCauseFunc
	idle   *time.Timer
	limit  time.Duration
}

func (p *HTTPProvider) newExchange(parent context.Context) *exchange {
	bounded, stop := context.WithTimeout(parent, requestTimeout)
	ctx, cancel := context.WithCancelCause(bounded)
	x := &exchange{parent: parent, ctx: ctx, limit: p.idleTimeout}
	x.cancel = func(cause error) { cancel(cause); stop() }
	x.idle = time.AfterFunc(x.limit, func() { cancel(ErrIdleTimeout) })
	x.idle.Stop()
	return x
}

// failure names why a wait ended, or classifies err as a transport failure.
func (x *exchange) failure(err error, deadline, other string) error {
	var network net.Error
	switch {
	case x.parent.Err() != nil:
		return ErrCancelled
	case context.Cause(x.ctx) == ErrIdleTimeout:
		return ErrIdleTimeout
	case errors.Is(context.Cause(x.ctx), context.DeadlineExceeded), errors.As(err, &network) && network.Timeout():
		return &Error{Kind: Transport, Message: deadline, Err: err}
	}
	return &Error{Kind: Transport, Message: other, Err: err}
}

// read returns the next body chunk. It returns io.EOF at the end.
func (x *exchange) read(body io.Reader, buffer []byte) (int, error) {
	if x.parent.Err() != nil {
		return 0, ErrCancelled
	}
	x.idle.Reset(x.limit)
	defer x.idle.Stop()
	for {
		n, err := body.Read(buffer)
		switch {
		case n > 0:
			return n, nil
		case err == io.EOF:
			return 0, io.EOF
		case err != nil:
			return 0, x.failure(err, "request deadline exceeded", "stream transport failed")
		}
	}
}

func (x *exchange) pause(delay time.Duration) error {
	select {
	case <-time.After(delay):
		return nil
	case <-x.ctx.Done():
		return x.failure(x.ctx.Err(), "deadline exceeded", "connection failed")
	}
}

// retryDelay returns the wait before a retry. Long or unreadable guidance is not
// shortened into an early retry.
func retryDelay(header http.Header, attempt int) (time.Duration, bool) {
	values := header.Values("retry-after")
	if len(values) == 0 {
		return 100 * time.Millisecond << attempt, true
	}
	seconds, ok := parseSeconds(values[0])
	if !ok || seconds > 2 {
		return 0, false
	}
	return time.Duration(seconds) * time.Second, true
}

func exhausted(err error, attempt int) error {
	var failure *Error
	if attempt == 0 || !errors.As(err, &failure) || failure.Kind == Cancelled {
		return err
	}
	return &Error{Kind: RetryExhausted, Attempts: attempt + 1, Source: failure}
}

// send posts the request and retries refused connections and gateway failures.
func (p *HTTPProvider) send(x *exchange, header http.Header, body []byte, events chan<- Event) (*http.Response, int, error) {
	// The idle limit covers the headers, with all their retries.
	x.idle.Reset(x.limit)
	defer x.idle.Stop()
	activity := func(a protocol.RequestActivity) { _ = Send(x.parent, events, ActivityEvent{a}) }
	for attempt := 0; ; attempt++ {
		request, err := http.NewRequestWithContext(x.ctx, http.MethodPost, p.endpoint.String(), bytes.NewReader(body))
		if err != nil {
			return nil, 0, &Error{Kind: Transport, Message: "request construction failed", Err: err}
		}
		request.Header = header.Clone()
		if attempt > 0 {
			activity(protocol.WaitingForModel)
		}
		response, err := httpClient().Do(request)
		var delay time.Duration
		switch {
		case err == nil:
			wait, retry := retryDelay(response.Header, attempt)
			if attempt >= p.retries || response.StatusCode < 502 || response.StatusCode > 504 || !retry {
				return response, attempt, nil
			}
			if err := response.Body.Close(); err != nil {
				return nil, attempt, exhausted(x.failure(err, "deadline exceeded", "response close failed"), attempt)
			}
			delay = wait
		case x.ctx.Err() == nil && attempt < p.retries && errors.Is(err, syscall.ECONNREFUSED):
			delay = 100 * time.Millisecond << attempt
		default:
			return nil, 0, exhausted(x.failure(err, "deadline exceeded", "connection failed"), attempt)
		}
		activity(protocol.Retrying)
		if err := x.pause(delay); err != nil {
			return nil, 0, err
		}
	}
}

func headerDiagnostics(header http.Header) map[string]string {
	out := map[string]string{}
	for _, name := range diagnosticHeaders {
		values := header.Values(name)
		if len(values) == 0 || strings.ContainsFunc(values[0], func(r rune) bool { return r != '\t' && (r < ' ' || r > '~') }) {
			continue
		}
		out[name] = values[0][:min(len(values[0]), 512)]
	}
	return out
}

// Stream implements Provider.
func (p *HTTPProvider) Stream(ctx context.Context, request Request, events chan<- Event) (reply Reply, failure error) {
	if err := request.CheckBudget(p.model); err != nil {
		return Reply{}, err
	}
	built := protocol.Trace(protocol.TraceRequestBuild)
	body, err := p.Payload(request)
	built()
	if err != nil {
		return Reply{}, err
	}
	defer protocol.Trace(protocol.TraceProvider)()
	header := http.Header{}
	header.Set("Content-Type", "application/json")
	header.Set("Accept", "text/event-stream")
	// An empty value stops the default user agent of Go.
	header.Set("User-Agent", "")
	if p.usesGenerate() {
		header.Set("Accept", "application/json, text/event-stream")
	}
	if err := p.authorize(header, request); err != nil {
		return Reply{}, err
	}
	if p.kind.IsCommandCode() {
		// Command Code rejects a request without a stable conversation id.
		id, _ := ctx.Value(conversationKey{}).(string)
		if !safeHeaderValue(id) {
			id = p.sessionID(request)
		}
		header.Set("CommandCode-Session-Id", id)
	}
	if err := Send(ctx, events, RequestSentEvent{}); err != nil {
		return Reply{}, err
	}
	x := p.newExchange(ctx)
	defer x.cancel(nil)
	response, retries, err := p.send(x, header, body, events)
	if err != nil {
		return Reply{}, err
	}
	defer closeResponse(response.Body, &failure, ProviderError("response transport failed"))
	err = Send(ctx, events, ResponseHeadersEvent{response.StatusCode, retries, headerDiagnostics(response.Header)})
	if err != nil {
		return Reply{}, err
	}
	if response.StatusCode < 200 || response.StatusCode > 299 {
		return Reply{}, exhausted(rejection(p.kind, x, response, p.token), retries)
	}
	if p.usesGenerate() {
		return p.readCommandCode(x, response.Body, events)
	}
	return p.readEvents(x, response.Body, request, events)
}

// chunks passes each body chunk to handle and reports the first one.
func (x *exchange) chunks(body io.Reader, events chan<- Event, handle func([]byte) error) error {
	buffer := make([]byte, 32<<10)
	total, first := 0, true
	for {
		n, err := x.read(body, buffer)
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		if first {
			first = false
			if err := Send(x.parent, events, FirstResponseEvent{}); err != nil {
				return err
			}
		}
		if total += n; total > maxStreamBytes {
			return ProviderError("stream exceeds 16 MiB")
		}
		if err := handle(buffer[:n]); err != nil {
			return err
		}
	}
}

// truncateUTF8 cuts text to at most limit bytes without splitting a character.
func truncateUTF8(text string, limit int) string {
	if len(text) <= limit {
		return text
	}
	for limit > 0 && !utf8.RuneStart(text[limit]) {
		limit--
	}
	return text[:limit]
}
