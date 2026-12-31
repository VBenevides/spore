package harness

import (
	"encoding/json/v2"
	"os"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestUsageHistoryWindowsAndWriters(t *testing.T) {
	state := t.TempDir()
	var group sync.WaitGroup
	for range 4 {
		group.Go(func() {
			history := NewUsageHistory(state)
			for range 25 {
				if err := history.Record(1_000, "codex", nil, 1, 1); err != nil {
					t.Error(err)
				}
			}
		})
	}
	group.Wait()
	if got := NewUsageHistory(state).Summary("codex", nil, 1_000).ThirtyDays.Interactions; got != 100 {
		t.Fatal(got)
	}

	history := NewUsageHistory(t.TempDir())
	const now, week, month = uint64(2_000_000_000), uint64(7 * 86400), uint64(30 * 86400)
	a, b, missing := "a", "b", "missing"
	store := usageStore{Version: usageVersion, Entries: []usageEntry{
		{now - 60, "codex", &a, 10, 2}, {now - week - 60, "codex", &a, 100, 20},
		{now - month - 60, "codex", &a, 999, 999}, {now - 60, "codex", &b, 7, 1}, {now - 60, "claude", nil, 3, 1},
	}}
	data, err := json.Marshal(store)
	must(t, err)
	must(t, os.WriteFile(history.path, data, 0o600))
	got := history.Summary("codex", &a, now)
	if got.SevenDays != (protocol.UsageStats{Interactions: 1, InputTokens: 10, OutputTokens: 2}) ||
		got.ThirtyDays != (protocol.UsageStats{Interactions: 2, InputTokens: 110, OutputTokens: 22}) {
		t.Fatal(got)
	}
	all := history.Summaries(now)
	if history.Summary("codex", &b, now).SevenDays.Interactions != 1 || history.Summary("codex", &missing, now) != (protocol.LocalUsage{}) ||
		len(all) != 3 || all[UsageIdentity{Provider: "claude"}].ThirtyDays.Interactions != 1 {
		t.Fatal(all)
	}
}

func TestUsageHistoryBoundsAndBadInput(t *testing.T) {
	history := NewUsageHistory(t.TempDir())
	account := "bad\naccount"
	if history.Record(1, "bad\nprovider", nil, 1, 1) == nil || history.Record(1, "codex", &account, 1, 1) == nil ||
		history.Record(1, "", nil, 1, 1) == nil {
		t.Fatal("invalid identity accepted")
	}
	must(t, history.Record(100, "codex", nil, 0, 0))
	if len(history.Summaries(1_000)) != 0 {
		t.Fatal("empty usage was saved")
	}
	must(t, os.WriteFile(history.path, []byte("not json"), 0o600))
	if len(history.Summaries(1_000)) != 0 {
		t.Fatal("damaged file was read")
	}
	must(t, history.Record(1_000, "codex", nil, 1, 1))
	info, err := os.Stat(history.path)
	must(t, err)
	if len(history.Summaries(1_000)) != 1 || info.Mode().Perm() != 0o600 {
		t.Fatal(info.Mode())
	}
	const now = uint64(2_000_000_000)
	store := usageStore{Version: usageVersion}
	for index := range uint64(usageMaxEntries + 50) {
		store.Entries = append(store.Entries, usageEntry{now - index, "codex", nil, 1, 1})
	}
	data, err := json.Marshal(store)
	must(t, err)
	must(t, os.WriteFile(history.path, data, 0o600))
	must(t, history.Record(now, "codex", nil, 1, 1))
	must(t, history.Record(now-usageRetentionSecs-1, "codex", nil, 1, 1))
	entries := history.load().Entries
	if len(entries) > usageMaxEntries || len(entries) < usageMaxEntries-1 || slices.ContainsFunc(entries, func(e usageEntry) bool {
		return e.At+usageRetentionSecs <= now
	}) {
		t.Fatal(len(entries))
	}
}

func TestSharedEnvironmentParsingAndFile(t *testing.T) {
	values, err := parseSharedEnvironment("# comment\n\nSONAR_TOKEN='a=b#c'\nEMPTY=\nOTHER=\"$HOME $(touch forbidden)\"\r\n")
	if err != nil || values["SONAR_TOKEN"] != "a=b#c" || values["EMPTY"] != "" || values["OTHER"] != "$HOME $(touch forbidden)" {
		t.Fatal(values, err)
	}
	for _, text := range []string{"not-an-assignment", "1BAD=private", "A=private\nA=other", "A='private", "A=private\x00"} {
		_, err := parseSharedEnvironment(text)
		if err == nil || !strings.Contains(err.Error(), "line") || strings.Contains(err.Error(), "private") {
			t.Error(strconv.Quote(text), err)
		}
	}
	entries := func(count int) string {
		lines := ""
		for index := range count {
			lines += "K" + strconv.Itoa(index) + "=x\n"
		}
		return lines
	}
	if values, err := parseSharedEnvironment("A=" + strings.Repeat("x", 4096)); err != nil || len(values["A"]) != 4096 {
		t.Fatal(err)
	}
	if values, err := parseSharedEnvironment(entries(64)); err != nil || len(values) != 64 {
		t.Fatal(err)
	}
	for _, text := range []string{"A=" + strings.Repeat("x", 4097), entries(65)} {
		if _, err := parseSharedEnvironment(text); err == nil {
			t.Error("limit not applied")
		}
	}

	state := t.TempDir()
	path := state + "/environment.env"
	if values, err := LoadSharedEnvironment(state); err != nil || len(values) != 0 {
		t.Fatal(values, err)
	}
	info, err := os.Stat(path)
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal(info, err)
	}
	must(t, os.WriteFile(path, []byte("SONAR_TOKEN=example"), 0o600))
	values, err = LoadSharedEnvironment(state)
	data, readErr := os.ReadFile(path)
	if err != nil || readErr != nil || values["SONAR_TOKEN"] != "example" || string(data) != "SONAR_TOKEN=example" {
		t.Fatal(values, err, readErr)
	}
	must(t, os.WriteFile(path, []byte(strings.Repeat("#", maxSharedEnvironmentBytes+1)), 0o600))
	if _, err := LoadSharedEnvironment(state); err == nil || !strings.Contains(err.Error(), "320 KiB") {
		t.Fatal(err)
	}
	must(t, os.Remove(path))
	must(t, os.Mkdir(path, 0o700))
	if _, err := LoadSharedEnvironment(state); err == nil {
		t.Fatal("directory accepted")
	}
	must(t, os.Remove(path))
	must(t, os.WriteFile(state+"/target", []byte("SONAR_TOKEN=example"), 0o600))
	must(t, os.Symlink(state+"/target", path))
	if _, err := LoadSharedEnvironment(state); err == nil {
		t.Fatal("link accepted")
	}
}

func gitRepository(t *testing.T, name, email string) (string, string) {
	t.Helper()
	root := t.TempDir()
	must(t, exec.Command("git", "-C", root, "init", "-q").Run())
	global := root + "/gitconfig"
	must(t, os.WriteFile(global, []byte("[user]\n\tname = "+name+"\n\temail = "+email+"\n"), 0o600))
	return root, global
}

func gitValue(value *string) string {
	if value == nil {
		return "<none>"
	}
	return *value
}

func TestGitIdentityPrecedence(t *testing.T) {
	root, global := gitRepository(t, "Global User", "global@example.test")
	check := func(identity GitIdentity, name, email string) ResolvedGitIdentity {
		t.Helper()
		got := ResolveGitIdentityWithGlobal(root, identity, global, true)
		if gitValue(got.Name) != name || gitValue(got.Email) != email {
			t.Fatal(gitValue(got.Name), gitValue(got.Email))
		}
		return got
	}
	got := check(GitIdentity{}, "Global User", "global@example.test")
	if got.NameInherited.Source != GitGlobal {
		t.Fatal(got)
	}
	got = check(GitIdentity{Name: strPtr("Agent User"), Email: strPtr("agent@example.test")}, "Agent User", "agent@example.test")
	if got.NameInherited != nil || got.EmailInherited != nil {
		t.Fatal(got)
	}
	got = check(GitIdentity{Name: strPtr("")}, "", "global@example.test")
	if got.NameInherited != nil || !slices.Contains(got.Environment(), [2]string{"GIT_AUTHOR_NAME", ""}) {
		t.Fatal(got)
	}
	must(t, exec.Command("git", "-C", root, "config", "--local", "user.name", "Local User").Run())
	must(t, exec.Command("git", "-C", root, "config", "--local", "user.email", "local@example.test").Run())
	got = check(GitIdentity{}, "Local User", "local@example.test")
	if got.NameInherited.Source != GitLocal || got.EmailInherited.Source != GitLocal ||
		!slices.Contains(got.Environment(), [2]string{"GIT_AUTHOR_NAME", "Local User"}) ||
		!slices.Contains(got.Environment(), [2]string{"GIT_COMMITTER_EMAIL", "local@example.test"}) {
		t.Fatal(got)
	}
	empty := GitIdentity{Name: strPtr("Agent User"), Email: strPtr("")}
	must(t, empty.ValidateGitIdentity())
	got = check(empty, "Agent User", "")
	if got.EmailInherited != nil {
		t.Fatal(got)
	}
	command := exec.Command("git", "-C", root, "var", "GIT_AUTHOR_IDENT")
	command.Env = os.Environ()
	for _, pair := range got.Environment() {
		command.Env = append(command.Env, pair[0]+"="+pair[1])
	}
	output, err := command.CombinedOutput()
	if err != nil || !strings.HasPrefix(string(output), "Agent User <> ") {
		t.Fatal(string(output), err)
	}
}

func TestGitIdentityRejectsBadValues(t *testing.T) {
	root, global := gitRepository(t, "Bad\x01Name", "not-an-email")
	got := ResolveGitIdentityWithGlobal(root, GitIdentity{}, global, true)
	if got.Name != nil || got.Email != nil || len(got.Environment()) != 0 {
		t.Fatal(got)
	}
	if (GitIdentity{Name: strPtr(" padded ")}).ValidateGitIdentity() == nil ||
		(GitIdentity{Email: strPtr("not-an-email")}).ValidateGitIdentity() == nil ||
		(GitIdentity{Name: strPtr("Agent User"), Email: strPtr("agent@example.test")}).ValidateGitIdentity() != nil {
		t.Fatal("wrong validation")
	}
}
