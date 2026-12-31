// Package sandbox runs commands with isolation and process limits.
package sandbox

import (
	"fmt"
	"sync"

	"github.com/VBenevides/spore/internal/policy"
)

const (
	// MaxCommandTimeoutMS is the bound for process integrations: one hour.
	MaxCommandTimeoutMS = 3_600_000
	// MaxShellTimeoutMS is the longest explicit shell deadline. A shell
	// operation with a timeout of 0 has no deadline.
	MaxShellTimeoutMS = 2_147_483_647
	// DefaultShellTimeoutMS applies to a shell call without a timeout.
	DefaultShellTimeoutMS = 300_000
)

// ErrorKind tells why an operation did not complete.
type ErrorKind int

const (
	KindDenied ErrorKind = iota
	KindFailed
	KindCancelled
	// KindIO is an error of the system. Its text has no prefix.
	KindIO
)

// Error is an execution error.
type Error struct {
	Kind    ErrorKind
	Message string
}

func (e *Error) Error() string {
	switch e.Kind {
	case KindDenied:
		return "execution denied: " + e.Message
	case KindFailed:
		return "execution failed: " + e.Message
	case KindIO:
		return e.Message
	}
	return "operation cancelled" + cancelSuffix()
}

// Is matches ErrCancelled and errors of one kind with an empty message.
func (e *Error) Is(target error) bool {
	other, ok := target.(*Error)
	return ok && other.Kind == e.Kind && other.Message == ""
}

var (
	ErrDenied    = &Error{Kind: KindDenied}
	ErrFailed    = &Error{Kind: KindFailed}
	ErrCancelled = &Error{Kind: KindCancelled}
)

func denied(message string) error { return &Error{KindDenied, message} }
func failed(message string, arguments ...any) error {
	if len(arguments) > 0 {
		message = fmt.Sprintf(message, arguments...)
	}
	return &Error{KindFailed, message}
}

var (
	cancelMu     sync.Mutex
	cancelReason string
)

// SetCancelReason records why the process cancels. The first reason stays.
func SetCancelReason(reason string) {
	cancelMu.Lock()
	defer cancelMu.Unlock()
	if cancelReason == "" {
		cancelReason = reason
	}
}

// ClearCancelReason removes the recorded reason.
func ClearCancelReason() {
	cancelMu.Lock()
	defer cancelMu.Unlock()
	cancelReason = ""
}

func cancelSuffix() string {
	cancelMu.Lock()
	defer cancelMu.Unlock()
	if cancelReason == "" {
		return ""
	}
	return ": " + cancelReason
}

// Output is the result of one operation.
type Output struct {
	Stdout    string `json:"stdout"`
	Stderr    string `json:"stderr"`
	ExitCode  int    `json:"exit_code"`
	Truncated bool   `json:"truncated"`
}

// Profile states what one environment can see and use.
type Profile struct {
	Workspace     string   `json:"workspace"`
	ReadOnlyRoots []string `json:"read_only_roots"`
	WritableRoots []string `json:"writable_roots"`
	ReadOnlyHome  bool     `json:"read_only_home"`

	Environment        map[string]string `json:"environment"`
	SharedEnvironment  map[string]string `json:"shared_environment"`
	InheritEnvironment bool              `json:"inherit_environment"`
	HostPaths          bool              `json:"host_paths"`

	Home     string       `json:"home"`    // empty: a temporary home
	Scratch  string       `json:"scratch"` // empty: the system temporary directory
	Network  bool         `json:"network"`
	SSHAgent string       `json:"ssh_agent"`
	Limits   Limits       `json:"limits"`
	Quota    QuotaRequest `json:"quota"`

	ScratchLimitMB   uint64 `json:"scratch_limit_mb"`
	AllowUnsandboxed bool   `json:"allow_unsandboxed"`

	// DenyPaths are the path rules. Nil selects the default rules. An empty
	// value removes all rules.
	DenyPaths   *policy.DenyPaths `json:"deny_paths"`
	DenyHome    string            `json:"deny_home"`
	DownloadDir string            `json:"download_dir"`

	// DocumentCache is a directory for extracted documents. Empty gives a
	// private directory for each environment.
	DocumentCache   string `json:"document_cache"`
	NoDocumentCache bool   `json:"no_document_cache"`
}
