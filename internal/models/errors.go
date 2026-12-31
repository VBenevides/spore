package models

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"io/fs"
	"math"
	"net"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// Messages of the admission failures.
const (
	NoAPIKey          = "API key is not configured"
	SubscriptionRoute = "route holds subscription credentials; select the intended route"
	NoModelList       = "subscription route does not publish a model list"
)

// unreadableRetryAfter marks a retry-after value that is not a number.
const unreadableRetryAfter = time.Duration(math.MaxInt64)

const (
	diagnosticTextChars  = 240
	diagnosticChainDepth = 6
)

// ErrorKind classifies a model failure.
type ErrorKind uint8

// Failure classes.
const (
	Invalid ErrorKind = iota
	ProviderFailed
	IncompleteToolCall
	ProviderRejected
	Transport
	StreamIdleTimeout
	RetryExhausted
	CredentialStoreBusy
	EmptyReply
	Cancelled
	Quota
	ContextLimit
	IO
)

// Error is a typed model failure.
type Error struct {
	Kind    ErrorKind
	Message string
	// Status and RetryAfter apply to ProviderRejected.
	Status     int
	RetryAfter *time.Duration
	// Attempts and Source apply to RetryExhausted.
	Attempts int
	Source   *Error
	// Tool applies to IncompleteToolCall.
	Tool *ToolArgumentDiagnostic
	// Err is the cause of Transport and IO failures.
	Err error
}

// ToolArgumentDiagnostic holds only numbers. It never keeps argument text.
type ToolArgumentDiagnostic struct {
	ArgumentBytes      uint `json:"argument_bytes"`
	JSONLine           uint `json:"json_line"`
	JSONColumn         uint `json:"json_column"`
	JSONEOF            bool `json:"json_eof"`
	JSONSyntax         bool `json:"json_syntax"`
	CompleteJSONValues uint `json:"complete_json_values"`
	ChatFragments      uint `json:"chat_fragments"`
	UnindexedFragments uint `json:"unindexed_fragments"`
	IDFields           uint `json:"id_fields"`
	NameFields         uint `json:"name_fields"`
	ArgumentFragments  uint `json:"argument_fragments"`
}

// Sentinel failures. errors.Is matches them by kind.
var (
	ErrCancelled    = &Error{Kind: Cancelled}
	ErrQuota        = &Error{Kind: Quota}
	ErrContextLimit = &Error{Kind: ContextLimit}
	ErrIdleTimeout  = &Error{Kind: StreamIdleTimeout}
	ErrStoreBusy    = &Error{Kind: CredentialStoreBusy}
	ErrEmptyReply   = &Error{Kind: EmptyReply}
)

var (
	errImageType   = invalidRequest("image media type must be png, jpeg, or webp")
	errImageSize   = invalidRequest("image exceeds the size limit")
	errImageMagic  = invalidRequest("image bytes do not match the declared media type")
	errImageBase64 = invalidRequest("image data is not valid base64")
)

func invalidRequest(message string) *Error { return &Error{Kind: Invalid, Message: message} }

// InvalidError is a local validation failure.
func InvalidError(message string) *Error { return invalidRequest(message) }

// ProviderError is a provider failure that can be retried.
func ProviderError(message string) *Error { return &Error{Kind: ProviderFailed, Message: message} }

// Error implements error.
func (e *Error) Error() string {
	switch e.Kind {
	case Invalid:
		return "invalid model request: " + e.Message
	case ProviderFailed, ProviderRejected:
		return "provider failed: " + e.Message
	case IncompleteToolCall:
		return "provider sent invalid or incomplete JSON tool arguments. No tools from this response were executed"
	case Transport:
		return "provider failed: transport error: " + e.Message + transportCause(e.Err)
	case StreamIdleTimeout:
		return "provider stream idle timeout: no response data for 2 minutes"
	case RetryExhausted:
		return "provider recovery stopped after " + strconv.Itoa(e.Attempts) + " attempts: " + e.Source.Error()
	case CredentialStoreBusy:
		return "credential store is busy; retry the request"
	case EmptyReply:
		return "provider returned no final answer or tool calls"
	case Cancelled:
		return "operation cancelled"
	case Quota:
		return withDetail("provider quota is exhausted for this account route", e.Message)
	case ContextLimit:
		return withDetail("model context limit exceeded", e.Message)
	}
	return e.Err.Error()
}

func withDetail(text, detail string) string {
	if detail == "" {
		return text
	}
	return text + ": " + detail
}

// transportCause is the failure without the request URL.
func transportCause(err error) string {
	var request *url.Error
	if errors.As(err, &request) {
		err = request.Err
	}
	if err == nil {
		return ""
	}
	return errorDetail([]byte(err.Error()))
}

// Unwrap returns the cause.
func (e *Error) Unwrap() error {
	if e.Kind == RetryExhausted {
		return e.Source
	}
	return e.Err
}

// Is matches a sentinel by kind, and context.Canceled for a cancellation.
func (e *Error) Is(target error) bool {
	if target == context.Canceled {
		return e.Kind == Cancelled
	}
	other, ok := target.(*Error)
	return ok && other.Kind == e.Kind && other.Message == ""
}

// CanRetry reports whether only provider work failed. Validation, cancellation,
// quota, context limits, and an exhausted budget are not retried.
func (e *Error) CanRetry() bool {
	switch e.Kind {
	case ProviderFailed, Transport, IO, StreamIdleTimeout, CredentialStoreBusy, EmptyReply, IncompleteToolCall:
		return true
	case ProviderRejected:
		transient := e.Status == 408 || e.Status == 409 || e.Status == 425 || e.Status >= 500 && e.Status <= 599
		return transient && (e.RetryAfter == nil || *e.RetryAfter <= 2*time.Second)
	}
	return false
}

// RetryDelay is the wait before retry number retry.
func (e *Error) RetryDelay(retry int) time.Duration {
	if e.Kind == ProviderRejected && e.RetryAfter != nil {
		return *e.RetryAfter
	}
	return 100 * time.Millisecond << min(retry, 3)
}

// unwrapped is the failure that the retries wrapped.
func (e *Error) unwrapped() *Error {
	for e.Kind == RetryExhausted {
		e = e.Source
	}
	return e
}

// IsContextLimit reports a full context window, also after retries.
func (e *Error) IsContextLimit() bool { return e.unwrapped().Kind == ContextLimit }

// IsQuota reports an exhausted quota, also after retries.
func (e *Error) IsQuota() bool { return e.unwrapped().Kind == Quota }

// IsRouteUnavailable reports a rejection before any output, so another route
// can replay the request.
func (e *Error) IsRouteUnavailable() bool {
	e = e.unwrapped()
	switch e.Kind {
	case ProviderRejected:
		return e.Status == 401 || e.Status == 403 || e.Status == 404
	case Invalid:
		return e.Message == NoAPIKey || e.Message == SubscriptionRoute || e.Message == NoModelList
	}
	return false
}

func bounded(text string) string {
	runes := []rune(text)
	return string(runes[:min(len(runes), diagnosticTextChars)])
}

func ioKind(err error) string {
	switch {
	case errors.Is(err, fs.ErrNotExist):
		return "NotFound"
	case errors.Is(err, fs.ErrPermission):
		return "PermissionDenied"
	case errors.Is(err, fs.ErrExist):
		return "AlreadyExists"
	}
	return "Other"
}

// Diagnostic is a secret-free description for the journal. It never has a
// request URL, a credential, or a response body.
func (e *Error) Diagnostic() jsontext.Value {
	return mustEncode(e.diagnostic())
}

func (e *Error) diagnostic() map[string]any {
	kinds := []string{"invalid", "provider", "incomplete_tool_call", "provider_rejected", "transport",
		"stream_idle_timeout", "retry_exhausted", "credential_store_busy", "empty_reply", "cancelled",
		"quota", "context_limit", "io"}
	out := map[string]any{"kind": kinds[e.Kind]}
	switch e.Kind {
	case Invalid, ProviderFailed:
		out["message"] = bounded(e.Message)
	case ProviderRejected:
		out["http_status"] = e.Status
		out["message"] = bounded(e.Message)
		var retry any
		if e.RetryAfter != nil {
			retry = e.RetryAfter.Milliseconds()
			if *e.RetryAfter == unreadableRetryAfter {
				retry = uint64(math.MaxUint64)
			}
		}
		out["retry_after_ms"] = retry
	case RetryExhausted:
		out["attempts"] = e.Attempts
		out["source"] = e.Source.diagnostic()
	case IncompleteToolCall:
		if e.Tool != nil {
			out["tool_arguments"] = e.Tool
		}
	case IO:
		out["io_kind"] = ioKind(e.Err)
	case Transport:
		e.transportDiagnostic(out)
	}
	return out
}

func (e *Error) transportDiagnostic(out map[string]any) {
	scrub := func(text string) string {
		var request *url.Error
		if errors.As(e.Err, &request) && request.URL != "" {
			text = strings.ReplaceAll(text, request.URL, "[url]")
		}
		return bounded(text)
	}
	causes := []string{}
	for next := errors.Unwrap(e.Err); next != nil && len(causes) < diagnosticChainDepth; next = errors.Unwrap(next) {
		causes = append(causes, scrub(next.Error()))
	}
	var network net.Error
	var operation *net.OpError
	connect := errors.As(e.Err, &operation) && operation.Op == "dial"
	out["message"] = e.Message
	out["detail"] = ""
	if e.Err != nil {
		out["detail"] = scrub(e.Err.Error())
	}
	out["causes"] = causes
	out["is_timeout"] = errors.As(e.Err, &network) && network.Timeout()
	out["is_connect"] = connect
}
