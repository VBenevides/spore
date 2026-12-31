package models

// Rejection classification. Every failure carries the provider's own text.

import (
	"io"
	"math"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"
)

const (
	rejectionBytes    = 16 << 10
	rejectionTimeout  = 3 * time.Second
	providerTextBytes = 4 << 10
	// Shorter values are placeholder keys of local endpoints.
	maskedSecretBytes = 8
)

// providerText is the provider's explanation on one line. It masks the
// credentials that the request sent and drops terminal control characters.
func providerText(data []byte, secrets ...Secret) string {
	text := string(data)
	for _, secret := range secrets {
		if sent := secret.Expose(); len(sent) >= maskedSecretBytes {
			text = strings.ReplaceAll(text, sent, secret.String())
		}
	}
	text = strings.Map(func(r rune) rune {
		if !unicode.IsPrint(r) {
			return ' '
		}
		return r
	}, strings.ToValidUTF8(text, "\uFFFD"))
	text = strings.Join(strings.Fields(text), " ")
	if len(text) > providerTextBytes {
		text = truncateUTF8(text, providerTextBytes) + " [truncated]"
	}
	return text
}

// errorDetail appends the provider text to a message, when there is any.
func errorDetail(data []byte, secrets ...Secret) string {
	if text := providerText(data, secrets...); text != "" {
		return ": " + text
	}
	return ""
}

// responseError is the status and the body of a rejected response.
func responseError(response *http.Response, secrets ...Secret) string {
	// A failed read keeps the part that arrived.
	data, _ := io.ReadAll(io.LimitReader(response.Body, rejectionBytes))
	return "HTTP " + strconv.Itoa(response.StatusCode) + errorDetail(data, secrets...)
}

var quotaCodes = []string{"insufficient_quota", "quota_exceeded", "usage_limit_reached", "billing_hard_limit"}

func rejection(kind Kind, x *exchange, response *http.Response, token Secret) error {
	status := response.StatusCode
	var retryAfter *time.Duration
	if values := response.Header.Values("retry-after"); len(values) > 0 {
		delay := unreadableRetryAfter
		if seconds, ok := parseSeconds(values[0]); ok && seconds <= uint64(math.MaxInt64/time.Second) {
			delay = time.Duration(seconds) * time.Second
		}
		retryAfter = &delay
	}
	timer := time.AfterFunc(rejectionTimeout, func() { x.cancel(ErrIdleTimeout) })
	data, err := io.ReadAll(io.LimitReader(response.Body, rejectionBytes+1))
	timer.Stop()
	var body value
	if err == nil && len(data) <= rejectionBytes {
		// A body that is not JSON keeps the empty value and is still shown.
		body, _ = parseValue(data)
	}
	if x.parent.Err() != nil {
		return ErrCancelled
	}
	route := map[Kind]string{Codex: "Codex subscription", Claude: "Claude subscription",
		CommandCode: "Command Code API", CommandCodeSub: "Command Code subscription", OpenAI: "OpenAI API",
		Anthropic: "Anthropic API", OpenCode: "OpenCode Zen", OpenCodeGo: "OpenCode Go"}[kind]
	if route == "" {
		route = "OpenAI-compatible endpoint"
	}
	detail := providerText(data, token)
	if detail == "" {
		detail = "request rejected (empty response body)"
	}
	message := route + " HTTP " + strconv.Itoa(status) + ": " + detail
	if status == 401 || status == 403 {
		return &Error{Kind: ProviderRejected, Status: status, Message: message}
	}
	if status == 413 || contextLimit(body) {
		return &Error{Kind: ContextLimit, Message: message}
	}
	code, ok := body.get("error", "code").str()
	if !ok {
		code = body.get("error", "type").text()
	}
	if status == 402 || status == 429 || slices.Contains(quotaCodes, code) {
		return &Error{Kind: Quota, Message: message}
	}
	if reported, ok := payloadStatus(body); ok {
		status = reported
	}
	return &Error{Kind: ProviderRejected, Status: status, Message: message, RetryAfter: retryAfter}
}

// payloadRejection classifies an error inside a stream. It never rotates an
// account, so quota stays a plain rejection.
func payloadRejection(body value, token Secret) error {
	const event = "provider emitted an error event"
	detail := errorDetail(body.encode(), token)
	if contextLimit(body) {
		return &Error{Kind: ContextLimit, Message: event + detail}
	}
	status, ok := payloadStatus(body)
	switch {
	case !ok:
		return ProviderError(event + detail)
	case status == 413:
		return &Error{Kind: ContextLimit, Message: event + detail}
	}
	return &Error{Kind: ProviderRejected, Status: status,
		Message: event + " (status " + strconv.Itoa(status) + ")" + detail}
}

var codeStatus = map[string]int{
	"authentication_error": 401, "invalid_api_key": 401, "unauthorized": 401,
	"permission_error": 403, "permission_denied": 403, "forbidden": 403,
	"rate_limit_error": 429, "rate_limit_exceeded": 429, "too_many_requests": 429,
	"insufficient_quota": 402, "quota_exceeded": 402, "usage_limit_reached": 402, "billing_hard_limit": 402,
	"invalid_request_error": 400, "invalid_function_parameters": 400, "invalid_json_schema": 400,
	"unsupported_parameter": 400, "content_policy_violation": 400, "content_filter": 400, "safety_block": 400,
	"model_not_found": 404, "unsupported_model": 404, "not_found_error": 404,
	"overloaded_error": 529,
}

func payloadStatus(body value) (int, bool) {
	for _, path := range [][]string{{"error", "code"}, {"error", "type"}, {"code"}, {"type"}} {
		if status, ok := codeStatus[body.get(path...).text()]; ok {
			return status, true
		}
	}
	for _, path := range [][]string{{"error", "status"}, {"error", "status_code"}, {"error", "code"},
		{"status"}, {"status_code"}, {"code"}} {
		v := body.get(path...)
		status, ok := v.uint()
		if text, isText := v.str(); isText {
			status, ok = parseSeconds(text)
		}
		if ok && status >= 100 && status <= 599 {
			return int(status), true
		}
	}
	return 0, false
}

// firstText is the first member that is a string.
func firstText(values ...value) string {
	for _, v := range values {
		if text, ok := v.str(); ok {
			return text
		}
	}
	return ""
}

// contextLimit detects a full context window from codes and messages.
func contextLimit(body value) bool {
	e := body.get("error")
	code := firstText(e.get("code"), e.get("type"), body.get("code"))
	if code == "context_length_exceeded" || code == "context_limit_exceeded" || code == "context_window_exceeded" {
		return true
	}
	message := asciiLower(firstText(e.get("message"), e, body.get("detail"), body.get("message")))
	return slices.ContainsFunc([]string{"context_length_exceeded", "context length", "context_limit",
		"context limit", "context_window", "context window", "maximum context", "max context",
		"maximum number of tokens", "too many tokens", "too many input tokens", "prompt is too long",
		"prompt too long", "input is too long", "input too long", "exceeds the context", "reduce the length"},
		func(marker string) bool { return strings.Contains(message, marker) })
}
