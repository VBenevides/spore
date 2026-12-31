package sandbox

import (
	"maps"
	"os"
	"slices"
	"strings"
	"unicode/utf8"
)

// AllowedShellEnvironment are the names that a profile can set.
var AllowedShellEnvironment = []string{
	"PATH", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TZ", "CARGO_HOME",
	"RUSTUP_HOME", "GOPATH", "GOCACHE", "GOMODCACHE", "PYTHONPYCACHEPREFIX",
	"GOTMPDIR", "TMPDIR", "GOROOT", "CARGO_TARGET_DIR", "PIP_CACHE_DIR",
	"npm_config_cache", "CC", "CXX", "PKG_CONFIG_PATH", "LD_LIBRARY_PATH",
	"GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME",
	"GIT_COMMITTER_EMAIL",
}

func validValue(value string) bool {
	return len(value) <= 4096 && !strings.ContainsRune(value, 0)
}

// ValidateShellEnvironment refuses names outside the allowed list.
func ValidateShellEnvironment(environment map[string]string) error {
	for _, key := range slices.Sorted(maps.Keys(environment)) {
		if !slices.Contains(AllowedShellEnvironment, key) || !validValue(environment[key]) {
			return denied("worker environment key or value is not permitted")
		}
	}
	return nil
}

func validName(name string) bool {
	for i, c := range name {
		letter := c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c == '_'
		if !letter && (i == 0 || c < '0' || c > '9') {
			return false
		}
	}
	return name != ""
}

// ValidateSharedEnvironment checks the values that the user shares.
func ValidateSharedEnvironment(environment map[string]string) error {
	valid := len(environment) <= 64
	for key, value := range environment {
		valid = valid && validName(key) && validValue(value)
	}
	if !valid {
		return denied("shared environment requires at most 64 valid keys and values of at most 4096 bytes without NUL")
	}
	return nil
}

var neverInherited = []string{
	"PWD", "OLDPWD", "SHLVL", "_", "OPENAI_API_KEY",
	"OPENAI_COMPATIBLE_API_KEY", "ANTHROPIC_API_KEY", "OPENCODE_API_KEY",
	"OPENCODE_GO_API_KEY", "PARALLEL_API_KEY", "EXA_API_KEY",
}

// InheritedEnvironment is the process environment without provider keys and
// Spore settings, as NAME=value rows.
func InheritedEnvironment() []string {
	var rows []string
	for _, row := range os.Environ() {
		key, _, found := strings.Cut(row, "=")
		if found && key != "" && utf8.ValidString(row) &&
			!slices.Contains(neverInherited, key) && !strings.HasPrefix(key, "SPORE_") {
			rows = append(rows, row)
		}
	}
	return rows
}
