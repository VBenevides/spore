package harness

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func listedSession(t *testing.T, config *Config, id, workspace string, records ...string) string {
	t.Helper()
	path := filepath.Join(config.StateDir, id+".jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, session)
	header := fmt.Sprintf(`{"type":"session","workspace":%q,"page_context_version":1}`, workspace)
	appendRecords(t, session, append([]string{header}, records...)...)
	return path
}

func promptAt(text string, at int) string {
	return fmt.Sprintf(`{"type":"message","at":%d,"message":{"role":"user","text":%q}}`, at, text)
}

func listedRows(config *Config) map[string]SessionRow {
	rows := map[string]SessionRow{}
	for _, row := range ListSessions(config, "current", false) {
		rows[row.ID] = row
	}
	return rows
}

func listConfig(t *testing.T) Config {
	t.Helper()
	config := DefaultConfig()
	config.Workspace, config.StateDir = t.TempDir(), filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(config.StateDir, 0o700); err != nil {
		t.Fatal(err)
	}
	return config
}

func TestSessionListSkipsBadFilesAndSortsNewest(t *testing.T) {
	config := listConfig(t)
	newest := listedSession(t, &config, "message-new", config.Workspace, promptAt("newest prompt", 200), promptAt("follow-up", 300))
	listedSession(t, &config, "message-old", config.Workspace, promptAt("older prompt", 100))
	listedSession(t, &config, "empty", config.Workspace)
	listedSession(t, &config, "other", t.TempDir(), promptAt("other workspace", 400))
	public := listedSession(t, &config, "bad-permissions", config.Workspace, promptAt("private content", 500))
	if err := os.Chmod(public, 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(config.StateDir, "invalid.jsonl"), []byte("{not json}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(newest, filepath.Join(config.StateDir, "alias.jsonl")); err != nil {
		t.Fatal(err)
	}
	rows := ListSessions(&config, "message-old", false)
	ids := []string{}
	for _, row := range rows {
		ids = append(ids, row.ID)
	}
	if !slices.Equal(ids, []string{"message-new", "message-old"}) {
		t.Fatal(ids)
	}
	row := rows[0]
	if row.Workspace != config.Workspace || row.Path != newest || row.Label != "follow-up" || row.Preview != "follow-up" ||
		row.Messages != 2 || row.Pages != 2 || row.Current || !rows[1].Current || *row.LastMessageAt != 300 {
		t.Fatalf("%+v", rows)
	}
}

func TestSessionListPagesAndPreviews(t *testing.T) {
	config := listConfig(t)
	large := func(role, letter string) string { return said(role, strings.Repeat(letter, 70_000)) }
	side := `{"type":"btw_message","prompt":"side","reply":"one"}`
	listedSession(t, &config, "pages", config.Workspace,
		said("user", "first"), large("assistant", "x"), side, side, said("user", "second"), side)
	// The last prompt is past both read windows and has large images.
	text := strings.Repeat("最新の依頼", 20)
	image := fmt.Sprintf(`{"media_type":"image/png","data":%q,"source":"first.png"}`, strings.Repeat("a", 70_000))
	path := listedSession(t, &config, "multipart", config.Workspace,
		said("user", "first prompt"), large("assistant", "x"),
		fmt.Sprintf(`{"type":"message","message":{"role":"user","text":%q,"images":[%s,%s]}}`, text, image, image),
		large("assistant", "y"), said("tool", "not the user prompt"))
	// A partly written prompt must not replace the last sent one.
	file, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0)
	if err != nil {
		t.Fatal(err)
	}
	testutil.Write(t, file, `{"type":"message","message":{"role":"user","text":"unfinished"}}`)
	testutil.Close(t, file)
	listedSession(t, &config, "empty-text", config.Workspace, said("user", "first prompt"), said("user", ""))

	rows := listedRows(&config)
	if row := rows["pages"]; row.Pages != 4 || row.Preview != "second" {
		t.Error("pages", row.Pages, row.Preview)
	}
	want := string([]rune(text)[:80])
	if row := rows["multipart"]; row.Preview != want || row.Label != want {
		t.Error("multipart", row.Preview)
	}
	if row, ok := rows["empty-text"]; !ok || row.Preview != "" || row.Label != "empty-text" {
		t.Error("empty text", row.Preview, row.Label)
	}
}
