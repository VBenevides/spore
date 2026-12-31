package tools

import (
	"strings"
	"testing"
)

func TestBoundedShellReturnsTerminalOutput(t *testing.T) {
	environment := testEnvironment(t, t.TempDir())
	text := mustCall(t, Builtins(), environment, "bash", `{"command":"printf inline-result","timeout_ms":10000}`)
	if !strings.Contains(text, "exit_code: 0") || !strings.Contains(text, "inline-result") {
		t.Error(text)
	}
}
