package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

// cleanupJournal writes count tool interactions of size bytes, a valid
// checkpoint over all but the newest one, and one live interaction.
func cleanupJournal(t *testing.T, state, id string, count, size int) string {
	t.Helper()
	session, path := newTestSession(t, state, id, "/work")
	defer testutil.Close(t, session)
	add := func(record any) {
		t.Helper()
		if err := session.Append(mustJSON(record)); err != nil {
			t.Fatal(err)
		}
	}
	interaction := func(index int) models.Message {
		user := models.UserMessage(fmt.Sprintf("question %d", index))
		call := fmt.Sprintf("call%d", index)
		request := models.AssistantText("working")
		request.ToolCalls = []models.ToolCall{{ID: call, Name: "bash", Arguments: jsontext.Value(`{"command":"true"}`)}}
		add(map[string]any{"type": "message", "message": user})
		add(map[string]any{"type": "message", "message": request})
		add(map[string]any{"type": "tool_intent", "id": call, "name": "bash"})
		add(map[string]any{"type": "tool_outcome", "id": call, "message": models.ToolMessage(call, strings.Repeat("x", size), false)})
		add(map[string]any{"type": "message", "message": models.AssistantText("answer")})
		return user
	}
	users := []models.Message{}
	for index := range count {
		users = append(users, interaction(index))
	}
	history, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	next := append([]models.Message{models.AssistantText("Summary")}, users...)
	next = append(next, history[len(history)-1])
	transition, err := agent.CheckpointTransition(session.Records(), history, next)
	if err != nil || transition == nil {
		t.Fatal("no checkpoint", err)
	}
	add(map[string]any{"type": "context_checkpoint", "through": transition.Through, "active_from": transition.ActiveFrom, "summary": transition.Summary, "preserved_users": transition.PreservedUsers})
	interaction(9999)
	return path
}

func toolTexts(t *testing.T, state, id string) []string {
	t.Helper()
	records, archive, err := ReadLiveLite(state, id)
	if err != nil {
		t.Fatal(err)
	}
	texts := []string{}
	for index, record := range records {
		if recordKind(record) != "tool_outcome" {
			continue
		}
		if archive != nil && index < archive.Archived() {
			original, err := archive.Read(index, index+1)
			if err != nil {
				t.Fatal(err)
			}
			record = original[0]
		}
		o, _ := parseObject(record)
		message, _ := objectObject(o, "message")
		text, _ := objectString(message, "text")
		texts = append(texts, text)
	}
	return texts
}

func readFile(t *testing.T, path string) []byte {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func TestCleanupShortensOnlyArchivedOutput(t *testing.T) {
	state := t.TempDir()
	path := cleanupJournal(t, state, "Prune001", 3, 20_000)
	history := func() string {
		session, err := OpenSession(path)
		if err != nil {
			t.Fatal(err)
		}
		defer testutil.Close(t, session)
		messages, err := session.History()
		if err != nil {
			t.Fatal(err)
		}
		return string(mustJSON(messages))
	}
	before, raw := history(), readFile(t, path)
	policy := StoragePolicy{ArchivedToolBytes: 0}
	if report := Clean(state, policy, nil); report.ToolsPruned != 0 || !bytes.Equal(readFile(t, path), raw) {
		t.Fatal("a zero limit changed output", report)
	}
	policy.ArchivedToolBytes = 8192
	if report := Clean(state, policy, nil); report.ToolsPruned != 3 || report.Errors != 0 {
		t.Fatal(report)
	}
	texts := toolTexts(t, state, "Prune001")
	if len(texts) != 4 || len(texts[3]) != 20_000 || len(texts[0]) >= 20_000 {
		t.Fatal("wrong outputs shortened")
	}
	if history() != before {
		t.Fatal("the active context changed")
	}
	raw = readFile(t, path)
	if report := Clean(state, policy, nil); report.ToolsPruned != 0 || !bytes.Equal(readFile(t, path), raw) {
		t.Fatal("a second pass rewrote the file", report)
	}
	policy.ArchivedToolBytes = 2048
	if report := Clean(state, policy, nil); report.ToolsPruned != 3 {
		t.Fatal(report)
	}
	if text := toolTexts(t, state, "Prune001")[0]; !strings.Contains(text, "2048 of 20000 bytes stored") {
		t.Fatal(text[len(text)-80:])
	}
}

func TestCleanupLeavesUnsafeJournalsUnchanged(t *testing.T) {
	policy := StoragePolicy{ArchivedToolBytes: 1024}
	check := func(state, path string, errors int) {
		t.Helper()
		before := readFile(t, path)
		report := Clean(state, policy, nil)
		if report.ToolsPruned != 0 || report.Errors != errors || !bytes.Equal(readFile(t, path), before) {
			t.Fatalf("%+v", report)
		}
	}
	rewriteLine := func(path, contains, old, replacement string) {
		t.Helper()
		lines := strings.Split(string(readFile(t, path)), "\n")
		for index := len(lines) - 1; index >= 0; index-- {
			if strings.Contains(lines[index], contains) && strings.Contains(lines[index], old) {
				lines[index] = strings.Replace(lines[index], old, replacement, 1)
				if err := os.WriteFile(path, []byte(strings.Join(lines, "\n")), 0o600); err != nil {
					t.Fatal(err)
				}
				return
			}
		}
		t.Fatal("no line with", contains, old)
	}

	// No checkpoint means that each output is still in the context.
	state := t.TempDir()
	session, path := newTestSession(t, state, "Plain001", "/work")
	for _, record := range []any{
		map[string]any{"type": "message", "message": models.UserMessage("q")},
		map[string]any{"type": "tool_outcome", "id": "a", "message": models.ToolMessage("a", strings.Repeat("z", 50_000), false)},
	} {
		if err := session.Append(mustJSON(record)); err != nil {
			t.Fatal(err)
		}
	}
	testutil.Close(t, session)
	check(state, path, 0)

	// A broken chain is reported and kept.
	state = t.TempDir()
	path = cleanupJournal(t, state, "Bad00001", 3, 20_000)
	rewriteLine(path, `"tool_intent"`, `"parent":`, `"parent":9`)
	check(state, path, 1)

	// A checkpoint that points outside the journal is not trusted.
	state = t.TempDir()
	path = cleanupJournal(t, state, "Inval001", 3, 20_000)
	rewriteLine(path, `"context_checkpoint"`, `"active_from":`, `"active_from":9999`)
	check(state, path, 1)

	// A journal with open permissions is refused.
	state = t.TempDir()
	path = cleanupJournal(t, state, "Perm0001", 2, 4000)
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := OpenIdleJournal(path); err == nil {
		t.Fatal("opened a public journal")
	}
	check(state, path, 1)
}

func TestCleanupKeepsHeldAndRecentJournals(t *testing.T) {
	state := t.TempDir()
	path := cleanupJournal(t, state, "Held0001", 2, 20_000)
	policy := StoragePolicy{SessionHours: 168, ArchivedToolBytes: 1024}
	old := time.Now().Add(-30 * 24 * time.Hour)
	if err := os.Chtimes(path, old, old); err != nil {
		t.Fatal(err)
	}
	session, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	before := readFile(t, path)
	report := Clean(state, policy, nil)
	if report.SessionsDeleted != 0 || report.ToolsPruned != 0 || report.LiveSkipped == 0 || !bytes.Equal(readFile(t, path), before) {
		t.Fatalf("held journal %+v", report)
	}
	testutil.Close(t, session)

	// The lock stays with the new file after a prune replaces it.
	journal, err := OpenIdleJournal(path)
	if err != nil || journal == nil {
		t.Fatal(err)
	}
	if pruned, _, err := journal.PruneArchivedTools(1024); pruned != 2 || err != nil {
		t.Fatal(pruned, err)
	}
	if other, err := OpenIdleJournal(path); other != nil || err != nil {
		t.Fatal("second owner after a prune", err)
	}
	if _, err := OpenSession(path); err == nil {
		t.Fatal("a writer opened a journal under maintenance")
	}

	// An old journal is deleted only after its owner releases it.
	testutil.Close(t, journal.file)
	if err := os.Chtimes(path, old, old); err != nil {
		t.Fatal(err)
	}
	if report := Clean(state, policy, nil); report.SessionsDeleted != 1 {
		t.Fatalf("%+v", report)
	}
	if _, err := os.Lstat(path); !os.IsNotExist(err) {
		t.Fatal("journal remains", err)
	}
}
