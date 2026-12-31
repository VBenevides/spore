//go:build !unix

package tui

// Safe key tracing needs Unix file checks.
func traceKey(Key) {}
