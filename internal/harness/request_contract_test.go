package harness

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
)

func TestRequestKindAndTitles(t *testing.T) {
	bugs := []string{"Fix the crash when resuming a session", "BUG: export is broken", "The server fails to start",
		"It doesn't work after login", "Getting an error on save"}
	for _, text := range bugs {
		if DetectRequestKind(text) != RequestBug {
			t.Error(text)
		}
	}
	for _, text := range []string{"Add an export command", "Support custom themes", "Implement /request", "Improve the help text"} {
		if DetectRequestKind(text) != RequestFeature {
			t.Error(text)
		}
	}
	if RequestFeature.Label() != "FEAT" || RequestBug.Label() != "BUG" ||
		!strings.Contains(RequestFeature.Template(), "# Feature request:") || !strings.Contains(RequestBug.Template(), "# Bug report:") {
		t.Fatal("labels or templates")
	}
	for input, want := range map[string]string{"  Export Sessions!  ": "export-sessions", "a/b_c": "a-b-c", "***": "",
		strings.Repeat("a", MaxSlugBytes+10): strings.Repeat("a", MaxSlugBytes)} {
		if got := Slug(input); got != want {
			t.Error(input, got)
		}
	}
	document := "# Feature request: Export sessions\n\n## Summary\n"
	if body := WithVersionHeader(document); body != "> Spore version: "+SporeVersion+"\n\n"+document {
		t.Fatal(body)
	}
	for input, want := range map[string]string{
		document: "Export sessions", WithVersionHeader(document): "Export sessions",
		WithVersionHeader("plain title\n"):                 "plain title",
		"# Bug report: Crash on resume\n":                  "Crash on resume",
		"## Title\n\nRestore cancelled turns\n":            "Restore cancelled turns",
		"Title: Export sessions\n":                         "Export sessions",
		"# Feature request: <short title>\n\n## Summary\n": "", "": "",
	} {
		got := ExtractTitle(input)
		if (got == nil) != (want == "") || got != nil && *got != want {
			t.Error(input, got)
		}
	}
}

func TestRequestContextAndDocumentFiles(t *testing.T) {
	history := []models.Message{}
	for index := range 25 {
		history = append(history, models.UserMessage("m"+encodeUint(uint64(index))))
	}
	context := RecentContext(history)
	if len(context) != MaxContextMessages || context[0].Text != "m5" || context[len(context)-1].Text != "m24" {
		t.Fatal(context)
	}
	large := []models.Message{}
	for range 10 {
		large = append(large, models.UserMessage(strings.Repeat("x", 4096)))
	}
	if got := RecentContext(large); len(got) != 6 || len(got)*4096 != MaxContextBytes {
		t.Fatal(len(got))
	}

	now := time.Unix(1_700_000_000, 0)
	name := Filename(now, RequestBug, "Crash on resume")
	if !regexp.MustCompile(`^\d{4}-\d{2}-\d{2}-\d{2}h-\d{2}m_BUG_crash-on-resume\.md$`).MatchString(name) ||
		!strings.HasSuffix(Filename(now, RequestFeature, "***"), "_FEAT_request.md") {
		t.Fatal(name)
	}
	state := t.TempDir()
	stem := strings.TrimSuffix(Filename(now, RequestFeature, "Export sessions"), ".md")
	for _, suffix := range []string{".md", "-2.md", "-3.md"} {
		path, err := writeDocumentAt(state, now, RequestFeature, "Export sessions", "body\n")
		must(t, err)
		data, err := os.ReadFile(path)
		must(t, err)
		info, err := os.Stat(path)
		must(t, err)
		if filepath.Base(path) != stem+suffix || string(data) != "body\n" || info.Mode().Perm() != 0o600 {
			t.Fatal(path, info.Mode())
		}
	}
	info, err := os.Stat(RequestsDir(state))
	must(t, err)
	if info.Mode().Perm()&0o077 != 0 {
		t.Fatal(info.Mode())
	}
}
