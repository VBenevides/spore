package policy

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

func denyMatcher(t *testing.T, paths DenyPaths) *DenyMatcher {
	t.Helper()
	matcher, err := NewDenyMatcher(paths, "/home/u")
	if err != nil {
		t.Fatal(err)
	}
	return matcher
}

// checkDenied checks each path for both listed results of one access.
func checkDenied(t *testing.T, matcher *DenyMatcher, access Access, want bool, paths ...string) {
	t.Helper()
	for _, path := range paths {
		if rule, denied := matcher.Check(path, access); denied != want {
			t.Error(path, access.verb(), denied, rule)
		}
	}
}

func TestDefaultDenyRules(t *testing.T) {
	m := denyMatcher(t, DefaultDenyPaths())
	checkDenied(t, m, Read, true, "/home/u/.ssh", "/home/u/.ssh/id_rsa", "/home/u/.ssh/a/b/c/key", "/home/u/.spore/auth/token",
		"/home/u/.spore/auth.json", "/w/.env", "/w/a/b/.env", "/w/.env.local", "/w/a/.env.production")
	checkDenied(t, m, Read, false, "/home/u/.ssh-notes", "/home/u/.sshd", "/home/u/.ssh_backup/x", "/w/.environment", "/w/env",
		"/w/dotenv", "/w/a/.envrc", "/w/.env.example", "/w/a/.env.sample", "/home/u/.spore/approval-grants.json")
	for _, access := range []Access{Read, Write} {
		checkDenied(t, m, access, false, "/home/u/.spore/config.yml", "/home/u/.spore/settings.json", "/home/u/.spore/sessions/x.jsonl")
	}
	checkDenied(t, m, Write, true, "/home/u/.ssh/new_key", "/home/u/.aws/credentials")
	if rule, denied := m.Check("/home/u/.spore/approval-grants.json", Write); !denied || rule != (Denial{"deny_write", "~/.spore/approval-grants.json"}) {
		t.Fatal(rule, denied)
	}
	checkDenied(t, denyMatcher(t, DenyPaths{}), Read, false, "/home/u/.ssh/id_rsa")
}

func TestDenyRulesWithGlobBaseAndException(t *testing.T) {
	m := denyMatcher(t, DenyPaths{DenyRead: []string{"~/proj*/**", "~/lit/**"}})
	checkDenied(t, m, Read, true, "/home/u/proj1", "/home/u/proj1/a/b", "/home/u/lit", "/home/u/lit/a")
	checkDenied(t, m, Read, false, "/home/u/other", "/home/u/litter", "/home/u/pro")
	m = denyMatcher(t, DenyPaths{DenyRead: []string{"**/.env.*"}, DenyWrite: []string{"**/.env.example"}, AllowExceptions: []string{"**/.env.example"}})
	checkDenied(t, m, Read, false, "/w/.env.example")
	checkDenied(t, m, Write, true, "/w/.env.example")
}

func TestDenyListValidation(t *testing.T) {
	rows := []string{}
	for index := range maxDenyRows + 1 {
		rows = append(rows, fmt.Sprintf("/x/%d", index))
	}
	for want, paths := range map[string]DenyPaths{
		"deny_read has 33 rows":    {DenyRead: rows},
		"deny_read[0] is empty":    {DenyRead: []string{"  "}},
		"deny_write[0] is invalid": {DenyWrite: []string{"["}},
		"allow_exceptions[0]":      {AllowExceptions: []string{strings.Repeat("a", maxPatternBytes+1)}},
	} {
		if err := paths.Validate(); err == nil || !strings.Contains(err.Error(), want) {
			t.Error(want, err)
		}
	}
	defaults := DefaultDenyPaths()
	if err := defaults.Validate(); err != nil || len(defaults.DenyRead) > maxDenyRows || len(defaults.DenyWrite) > maxDenyRows {
		t.Fatal(err)
	}
}

func TestDenyFileVersions(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, DenyFileName)
	write := func(text string) (DenyPaths, error) {
		if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
		return LoadDenyPaths(dir)
	}
	old, err := write(`{"version":0,"deny_read":["~/.x/**"],"deny_write":[],"allow_exceptions":[]}`)
	if err != nil || !slices.Equal(old.DenyRead, []string{"~/.x/**"}) {
		t.Fatal(old, err)
	}
	if _, err := write(`{"version":2,"deny_read":[],"deny_write":[],"allow_exceptions":[]}`); !errors.Is(err, ErrDenyNewer) {
		t.Fatal(err)
	}
	for _, text := range []string{"not json", "", `{"version":1,"deny_read":["["],"deny_write":[],"allow_exceptions":[]}`} {
		if _, err := write(text); !errors.Is(err, ErrDenyInvalid) {
			t.Error(text, err)
		}
	}
}
