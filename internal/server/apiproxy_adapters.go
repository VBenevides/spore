package server

// Stateless provider calls. No chat history, journal, agent, or tools execute.

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"io"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Resolver returns the provider route for one request.
type Resolver func() (models.Provider, error)

// FamilyOf returns the endpoint family spoken by the current route.
type FamilyOf func() protocol.Family

// Handler answers one decoded proxy request. Path is the request endpoint.
type Handler func(ctx context.Context, method, path string, value jsontext.Value) *Response

// Response is a proxy HTTP response before wire framing.
type Response struct {
	status  int
	header  http.Header
	body    io.ReadCloser
	failure *failureSlot
}

func newResponse(status int, contentType string, body io.ReadCloser) *Response {
	header := make(http.Header)
	header.Set("Content-Type", contentType)
	header.Set("Cache-Control", "no-store")
	return &Response{status: status, header: header, body: body}
}

func errorResponse(status int, message string) *Response {
	failure := newFailureSlot()
	failure.set(message)
	body := proxyErrorBytes(message)
	response := newResponse(status, "application/json", io.NopCloser(bytesReader(body)))
	response.failure = failure // the request log names this reason
	return response
}

func jsonResponse(status int, value any) *Response {
	data := mustJSONText(value)
	return newResponse(status, "application/json", io.NopCloser(bytesReader(data)))
}

func adapterHandler(config protocol.ProxyConfig, resolver Resolver) Handler {
	family := protocol.RouteFamily(config.ProviderModel)
	return adapterHandlerWithFamily(config, resolver, func() protocol.Family { return family })
}

func adapterHandlerWithFamily(config protocol.ProxyConfig, resolver Resolver, family FamilyOf) Handler {
	return func(ctx context.Context, method, path string, value jsontext.Value) *Response {
		return respondAdapter(ctx, config, resolver, family, method, path, value)
	}
}

func createdNow() uint64 { return uint64(time.Now().Unix()) }

var adapterRequestID atomic.Uint64

func init() { adapterRequestID.Store(1) }

type adapterCallInfo struct {
	failure  *failureSlot
	protocol proxyProtocol
	model    string
	id       string
	created  uint64
}

func providerErrorStatus(cause error) (int, string) {
	// Only model failures carry provider text. Other errors can name local files.
	detail := ""
	var failure *models.Error
	if errors.As(cause, &failure) && failure.Kind != models.IO {
		detail = ": " + failure.Error()
	}
	var quota interface{ IsQuota() bool }
	if errors.As(cause, &quota) && quota.IsQuota() {
		return http.StatusTooManyRequests, "Provider quota is unavailable" + detail
	}
	var contextLimit interface{ IsContextLimit() bool }
	if errors.As(cause, &contextLimit) && contextLimit.IsContextLimit() {
		return http.StatusBadRequest, "Provider context limit exceeded" + detail
	}
	return http.StatusBadGateway, "Provider request failed" + detail
}

func replyBounded(reply *models.Reply) bool {
	if len(reply.Text) > 8*1024*1024 {
		return false
	}
	if reply.ToolCalls == nil {
		return true
	}
	encoded, err := protocol.Encode(reply.ToolCalls)
	return err == nil && len(encoded) <= 1024*1024
}

func modelList(model string, created uint64) any {
	return map[string]any{
		"object": "list",
		"data": []any{map[string]any{
			"id": model, "object": "model", "created": created, "owned_by": "spore",
		}},
	}
}

func respondAdapter(ctx context.Context, config protocol.ProxyConfig, resolver Resolver, family FamilyOf, method, path string, value jsontext.Value) *Response {
	created := createdNow()
	if method == http.MethodGet {
		return listModels(path, resolver, created)
	}
	openai, anthropic := config.Compatibility.Serves(family())
	if path == "/v1/messages/count_tokens" && anthropic {
		return countTokenEstimate(value)
	}
	var chosen proxyProtocol
	switch {
	case path == "/v1/chat/completions" && openai:
		chosen = protoChat
	case path == "/v1/responses" && openai:
		chosen = protoResponses
	case path == "/v1/messages" && anthropic:
		chosen = protoMessages
	default:
		return errorResponse(http.StatusNotFound, "API endpoint is disabled or unknown")
	}
	decoded, err := decodeProxy(chosen, value)
	if err != nil {
		return errorResponse(http.StatusBadRequest, err.Error())
	}
	var structured jsontext.Value
	if decoded.hasFormat {
		structured = decoded.responseFormat
		decoded.request.System = structuredSystem(decoded.request.System, structured)
	}
	provider, err := resolver()
	if err != nil {
		return errorResponse(http.StatusServiceUnavailable, err.Error())
	}
	call := adapterCallInfo{
		failure: newFailureSlot(), protocol: chosen, model: provider.Model().ID,
		id:      "spore_" + strconv.FormatUint(created, 10) + "_" + strconv.FormatUint(adapterRequestID.Add(1)-1, 10),
		created: created,
	}
	if decoded.stream {
		return streamResponse(provider, decoded, call)
	}
	return completeOnce(ctx, provider, decoded.request, call, structured != nil)
}

func listModels(path string, resolver Resolver, created uint64) *Response {
	if path != "/v1/models" {
		return errorResponse(http.StatusNotFound, "API endpoint is disabled or unknown")
	}
	provider, err := resolver()
	if err != nil {
		return errorResponse(http.StatusServiceUnavailable, err.Error())
	}
	return jsonResponse(http.StatusOK, modelList(provider.Model().ID, created))
}

func countTokenEstimate(value jsontext.Value) *Response {
	estimate, err := countTokensEstimate(value)
	if err != nil {
		return errorResponse(http.StatusBadRequest, err.Error())
	}
	return jsonResponse(http.StatusOK, map[string]any{
		"input_tokens": estimate,
		"estimate":     true,
		"note":         "Estimated from content size. The provider reports exact usage on a real request.",
	})
}

func structuredSystem(system string, format jsontext.Value) string {
	return strings.TrimRightFunc(system, unicode.IsSpace) + "\n\nReturn one JSON value and no other text. Do not use code fences.\nThe value must match this JSON schema:\n" + string(format)
}

type providerResult struct {
	reply models.Reply
	err   error
}

func completeOnce(ctx context.Context, provider models.Provider, request models.Request, call adapterCallInfo, structured bool) *Response {
	providerCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	events := make(chan models.Event, 32)
	resultCh := make(chan providerResult, 1)
	go func() {
		reply, err := provider.Stream(providerCtx, request, events)
		close(events)
		resultCh <- providerResult{reply, err}
	}()
	for range events {
	}
	result := <-resultCh
	if result.err == nil {
		if structured && !jsontext.Value(result.reply.Text).IsValid() {
			return errorResponse(http.StatusBadGateway, "Structured output was requested but the provider did not return JSON")
		}
		if !replyBounded(&result.reply) {
			return errorResponse(http.StatusBadGateway, "Provider output exceeds the size limit")
		}
		rendered := models.RenderReply(call.protocol.wire(), result.reply, call.model, call.id, call.created)
		return jsonResponse(http.StatusOK, rendered)
	}
	status, message := providerErrorStatus(result.err)
	return errorResponse(status, message)
}

type streamBody struct {
	chunks  chan string
	done    chan struct{}
	cancel  context.CancelFunc
	current []byte
	once    sync.Once
	closed  bool
}

func (s *streamBody) Read(target []byte) (int, error) {
	for len(s.current) == 0 {
		if s.closed {
			return 0, io.EOF
		}
		select {
		case chunk, ok := <-s.chunks:
			if !ok {
				s.closed = true
				return 0, io.EOF
			}
			s.current = []byte(chunk)
		case <-s.done:
			s.closed = true
			return 0, io.EOF
		}
	}
	n := copy(target, s.current)
	s.current = s.current[n:]
	return n, nil
}

func (s *streamBody) Close() error {
	s.once.Do(func() {
		s.cancel()
		close(s.done)
	})
	return nil
}

func streamResponse(provider models.Provider, decoded decodedProxyRequest, call adapterCallInfo) *Response {
	ctx, cancel := context.WithCancel(context.Background())
	body := &streamBody{
		chunks: make(chan string, 8), done: make(chan struct{}), cancel: cancel,
	}
	go pumpStream(ctx, provider, decoded, call, body.chunks)
	response := newResponse(http.StatusOK, "text/event-stream", body)
	response.failure = call.failure
	return response
}

func pumpStream(ctx context.Context, provider models.Provider, decoded decodedProxyRequest, call adapterCallInfo, outgoing chan<- string) {
	defer close(outgoing)
	send := func(text string) bool {
		if ctx.Err() != nil {
			return false
		}
		select {
		case outgoing <- text:
			return true
		case <-ctx.Done():
			return false
		}
	}
	encoding := models.NewReplyStream(call.protocol.wire(), call.id, call.model, call.created, decoded.includeUsage)
	if !send(encoding.Start()) {
		return
	}
	events := make(chan models.Event, 32)
	resultCh := make(chan providerResult, 1)
	go func() {
		reply, err := provider.Stream(ctx, decoded.request, events)
		close(events)
		resultCh <- providerResult{reply, err}
	}()
	finish := func(result providerResult) {
		text := ""
		if result.err == nil {
			if !replyBounded(&result.reply) {
				message := "Provider output exceeds the size limit"
				call.failure.set(message)
				text = encoding.Error(message)
			} else if encoded, err := encoding.Finish(result.reply); err != nil {
				call.failure.set(err.Error())
				text = encoding.Error(err.Error())
			} else {
				text = encoded
			}
		} else {
			_, message := providerErrorStatus(result.err)
			call.failure.set(message)
			text = encoding.Error(message)
		}
		send(text)
	}
	for {
		select {
		case <-ctx.Done():
			return
		case event, ok := <-events:
			if !ok {
				select {
				case <-ctx.Done():
					return
				case result := <-resultCh:
					finish(result)
					return
				}
			}
			if delta, ok := event.(models.TextDeltaEvent); ok {
				text, err := encoding.Text(delta.Text)
				if err != nil {
					call.failure.set(err.Error())
					send(encoding.Error(err.Error()))
					return
				}
				if !send(text) {
					return
				}
			}
		}
	}
}

func adapterCall(handler Handler, path string, value jsontext.Value) *Response {
	return handler(context.Background(), http.MethodPost, path, value)
}

func adapterGet(handler Handler, path string) *Response {
	return handler(context.Background(), http.MethodGet, path, jsontext.Value("null"))
}
