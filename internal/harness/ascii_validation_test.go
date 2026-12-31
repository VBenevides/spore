package harness

import (
	"strings"
	"testing"
)

func TestASCIINameValidatorsKeepTheirAllowedCharacters(t *testing.T) {
	state := t.TempDir()
	check := BackgroundCheck{Configuration: "commands.json", Command: "unit", Inputs: []string{"source.go"}, TimeoutMS: 1000}
	server := DiagnosticServer{Configuration: "commands.json", Server: "server", Language: "go"}
	for _, test := range []struct {
		name     string
		extra    string
		validate func(string) bool
	}{
		{"candidate", "-_", validCandidateID},
		{"application", "-_", func(name string) bool { return validApplicationName(name, 64) }},
		{"component", "-_", func(name string) bool { return validComponent(name, 64) }},
		{"resource", "-_", resourceValidName},
		{"scope", "-_", func(name string) bool { _, ok := scopeDir(state, name); return ok }},
		{"background-check", "-", func(name string) bool { return validBackgroundCheck(name, check) }},
		{"diagnostic-extension", "", func(name string) bool { return validDiagnosticMapping(name, server) }},
		{"scratch", "", func(name string) bool { return isSessionScratch("AA" + name + "ZZZ") }},
		// This parser also accepts '=' here: it starts the value in a=z=value.
		{"environment-assignment", "_=", func(name string) bool { return setsEnvironment(name + "=value") }},
		{"mcp-tool", "-_", func(name string) bool { return mcpValidateToolName(name) == nil }},
		{"mcp-server", "_", func(name string) bool { return mcpValidateServerName(name) == nil }},
		{"configured-mcp-tool", "-_", func(name string) bool {
			config := Config{Tools: []string{"mcp__server__" + name}}
			return config.validateTools() == nil
		}},
		{"configured-mcp-server", "_", func(name string) bool {
			config := Config{Tools: []string{"mcp__" + name + "__tool"}}
			return config.validateTools() == nil
		}},
	} {
		t.Run(test.name, func(t *testing.T) {
			allowed := "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz" + test.extra
			for value := range 256 {
				name := "a" + string([]byte{byte(value)}) + "z"
				want := strings.ContainsRune(allowed, rune(value))
				if got := test.validate(name); got != want {
					t.Errorf("byte 0x%02x: accepted=%v, want %v", value, got, want)
				}
			}
			for _, invalid := range []string{"", "../name", "two words", "a/b", "é", "🙂", "\xff"} {
				if test.validate(invalid) {
					t.Errorf("accepted invalid name %q", invalid)
				}
			}
		})
	}
}
