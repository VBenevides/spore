package harness

import (
	"encoding/json/jsontext"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func snapshotCacheApplication(t *testing.T) *Application {
	t.Helper()
	config := isolatedStateConfig(t)
	script := filepath.Join(t.TempDir(), "script.json")
	must(t, os.WriteFile(script, []byte("[]"), 0o600))
	config.Script = &script
	return openStateApplication(t, config, nil)
}

func assertSnapshotMetadata(t *testing.T, app *Application) {
	t.Helper()
	snapshot := app.Snapshot()
	encoded, err := protocol.Encode(app.History())
	must(t, err)
	if snapshot["raw_history_bytes"] != len(encoded) {
		t.Fatal("stale history count", snapshot["raw_history_bytes"], len(encoded))
	}
	pages := IndexPagesWithArchive(app.session.Records(), app.session.Archive())
	if snapshot["page_count"] != len(pages) {
		t.Fatal("stale page count")
	}
	var last any
	if len(pages) > 0 {
		last = pages[len(pages)-1]
	}
	if !reflect.DeepEqual(snapshot["page"], last) {
		t.Fatal("stale last page")
	}
}

func TestSnapshotMetadataEmptySingleAndEscapedHistory(t *testing.T) {
	app := snapshotCacheApplication(t)
	for _, history := range [][]models.Message{
		nil, {models.UserMessage("one")},
		{{Role: "assistant", Text: "界 e\u0301 👩‍💻 \n\t\"", ProviderData: jsontext.Value(`{"provider":[1e-7,1e6,null]}`)}},
	} {
		app.ReplaceHistory(history)
		assertSnapshotMetadata(t, app)
		first := app.snapshotCache.historyBytes
		assertSnapshotMetadata(t, app)
		if !app.snapshotCache.valid || first != app.snapshotCache.historyBytes {
			t.Fatal("unchanged snapshot rebuilt history")
		}
	}
}

func TestSnapshotMetadataAppendFavoritesDetachedAndWithdrawal(t *testing.T) {
	app := snapshotCacheApplication(t)
	assertSnapshotMetadata(t, app)
	for _, entry := range []string{
		said("user", "first"), said("assistant", "answer"),
		`{"type":"btw_message","prompt":"side","reply":"detached"}`,
		said("user", "latest"),
	} {
		appendRecords(t, app.session, entry)
		history, err := app.session.History()
		must(t, err)
		app.ReplaceHistory(history)
		assertSnapshotMetadata(t, app)
	}
	pages := IndexPages(app.session.Records())
	latest := pages[len(pages)-1].PromptID
	appendRecords(t, app.session, fmt.Sprintf(`{"type":"page_favorite","prompt_id":%d,"favorite":true}`, latest))
	assertSnapshotMetadata(t, app)
	_, err := app.WithdrawLastPrompt()
	must(t, err)
	assertSnapshotMetadata(t, app)
}

func TestSnapshotMetadataCacheRejectsAliasedHistoryAndPageMutation(t *testing.T) {
	app := snapshotCacheApplication(t)
	history := []models.Message{{Role: "assistant", Text: "text", ProviderData: jsontext.Value(`{"x":1}`), ToolCalls: []models.ToolCall{{ID: "call", Name: "read", Arguments: jsontext.Value(`{"path":"file"}`)}}}}
	app.ReplaceHistory(history)
	before := app.Snapshot()["raw_history_bytes"]
	history[0].Text = "external longer text"
	history[0].ProviderData[2] = 'z'
	history[0].ToolCalls[0].Arguments[2] = 'z'
	copy := app.History()
	copy[0].ProviderData[2] = 'q'
	copy[0].ToolCalls[0].Arguments[2] = 'q'
	if got := app.Snapshot()["raw_history_bytes"]; got != before {
		t.Fatal("borrowed data changed cache", before, got)
	}
	if app.History()[0].Text != "text" {
		t.Fatal("history alias escaped")
	}
	appendRecords(t, app.session, said("user", "page"))
	first := app.Snapshot()["page"].(protocol.Page)
	if first.Archived == nil {
		t.Fatal("missing archive status")
	}
	*first.Archived = !*first.Archived
	assertSnapshotMetadata(t, app)
}

func TestSnapshotMetadataConcurrentReadersAndHistoryReplacement(t *testing.T) {
	app := snapshotCacheApplication(t)
	histories := [][]models.Message{{models.UserMessage("small")}, {models.UserMessage(strings.Repeat("界", 1000))}}
	expected := map[int]bool{}
	for _, history := range histories {
		encoded, err := protocol.Encode(history)
		must(t, err)
		expected[len(encoded)] = true
	}
	app.ReplaceHistory(histories[0])
	var workers sync.WaitGroup
	for range 4 {
		workers.Go(func() {
			for range 100 {
				count := app.Snapshot()["raw_history_bytes"].(int)
				if !expected[count] {
					t.Error("mixed snapshot generation", count)
				}
			}
		})
	}
	workers.Go(func() {
		for index := range 100 {
			app.ReplaceHistory(histories[index%len(histories)])
		}
	})
	workers.Wait()
	assertSnapshotMetadata(t, app)
}

func TestSnapshotMetadataFailedMutationKeepsValidGeneration(t *testing.T) {
	app := snapshotCacheApplication(t)
	appendRecords(t, app.session, said("user", "keep"))
	before := app.Snapshot()
	if err := app.session.Append(jsontext.Value(`{"type":"message","message":{"role":"user","text":"` + strings.Repeat("x", recordLimit) + `"}}`)); err == nil {
		t.Fatal("oversized mutation accepted")
	}
	after := app.Snapshot()
	if before["page_count"] != after["page_count"] || !reflect.DeepEqual(before["page"], after["page"]) || before["raw_history_bytes"] != after["raw_history_bytes"] {
		t.Fatal("failed mutation changed snapshot")
	}
}

func TestSnapshotMetadataCacheReleasesPreviousHistory(t *testing.T) {
	app := snapshotCacheApplication(t)
	history := make([]models.Message, 40)
	for index := range history {
		history[index] = models.UserMessage(strings.Repeat("x", 40*1024))
		history[index].ProviderData = mustJSON(map[string]any{"reasoning": strings.Repeat("e", 8*1024)})
	}
	app.ReplaceHistory(history)
	assertSnapshotMetadata(t, app)
	if app.snapshotCache.historyBytes < 1800000 {
		t.Fatal("fixture too small")
	}
	allocations := testing.AllocsPerRun(20, func() { app.mu.RLock(); app.historyByteCountLocked(); app.mu.RUnlock() })
	if allocations != 0 {
		t.Fatal("unchanged history count allocates", allocations)
	}
	app.ReplaceHistory(nil)
	if app.snapshotCache.historyFirst != nil || app.snapshotCache.valid {
		t.Fatal("old history retained in cache")
	}
	assertSnapshotMetadata(t, app)
}

func TestSnapshotMetadataCheckpointResetExternalAppendAndSwitch(t *testing.T) {
	app := snapshotCacheApplication(t)
	for index := range 3 {
		appendRecords(t, app.session, said("user", fmt.Sprintf("prompt %d", index)), said("assistant", "answer"))
	}
	assertSnapshotMetadata(t, app)
	pages := IndexPages(app.session.Records())
	appendRecords(t, app.session, fmt.Sprintf(`{"type":"context_checkpoint","through":%d,"active_from":%d,"summary":"facts"}`, pages[0].PromptID, pages[1].PromptID))
	assertSnapshotMetadata(t, app)
	appendRecords(t, app.session, `{"type":"context_checkpoint_reset"}`)
	assertSnapshotMetadata(t, app)
	handle := app.session.Handle()
	must(t, handle.Append(jsontext.Value(said("user", "external"))))
	assertSnapshotMetadata(t, app)
	must(t, app.SwitchSession(nil))
	assertSnapshotMetadata(t, app)
	if app.Snapshot()["page_count"] != 0 || app.Snapshot()["raw_history_bytes"] != 2 {
		t.Fatal("session switch retained old metadata")
	}
}

func BenchmarkSnapshotHistoryBytesCached(b *testing.B) {
	app := &Application{history: make([]models.Message, 40)}
	for index := range app.history {
		app.history[index] = models.UserMessage(strings.Repeat("x", 40*1024))
	}
	app.historyByteCountLocked()
	b.ReportAllocs()
	for b.Loop() {
		if app.historyByteCountLocked() < 1600000 {
			b.Fatal("history changed")
		}
	}
}

func BenchmarkSnapshotHistoryBytesRecompute(b *testing.B) {
	history := make([]models.Message, 40)
	for index := range history {
		history[index] = models.UserMessage(strings.Repeat("x", 40*1024))
	}
	b.ReportAllocs()
	for b.Loop() {
		encoded, err := protocol.Encode(history)
		if err != nil || len(encoded) < 1600000 {
			b.Fatal("history encoding failed", err)
		}
	}
}
