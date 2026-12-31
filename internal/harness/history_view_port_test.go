package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

// compareKeptHistory checks the incremental view against an independently opened
// copy. The original journal stays locked throughout the comparison.
func compareKeptHistory(t *testing.T, session *Session, path string, records ...string) {
	t.Helper()
	for _, record := range records {
		appendRecords(t, session, record)
		copyPath := filepath.Join(t.TempDir(), filepath.Base(path))
		data, err := os.ReadFile(path)
		must(t, err)
		must(t, os.WriteFile(copyPath, data, 0o600))
		fresh, err := OpenSessionComplete(copyPath)
		must(t, err)
		want, err := fresh.History()
		must(t, err)
		must(t, fresh.Close())
		got, err := session.History()
		must(t, err)
		if !reflect.DeepEqual(got, want) {
			t.Fatalf("history differs after %s\ngot: %#v\nwant: %#v", record, got, want)
		}
	}
}

func TestEveryAppendCheckpointAndReopenMatchesFreshHistory(t *testing.T) {
	path := filepath.Join(t.TempDir(), "View0001.jsonl")
	session, err := CreateNewSession(path)
	must(t, err)
	defer testutil.Close(t, session)
	compareKeptHistory(t, session, path,
		said("user", "one"),
		`{"type":"usage","usage":{"input_tokens":1,"output_tokens":1}}`,
		`{"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"a","name":"read","arguments":{}}]}}`,
		`{"type":"tool_intent","id":"a","name":"read"}`,
		`{"type":"tool_outcome","id":"a","message":{"role":"tool","text":"ok","tool_call_id":"a","is_error":false}}`,
		said("assistant", "first"),
		`{"type":"interaction_timing","prompt_id":1,"elapsed_ms":5,"status":"completed"}`,
		said("user", "two"),
		`{"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"b","name":"read","arguments":{}}]}}`,
	)
	interrupted, err := session.History()
	must(t, err)
	if len(interrupted) == 0 || interrupted[len(interrupted)-1].Role != "tool" {
		t.Fatal("interrupted call is not closed", interrupted)
	}
	compareKeptHistory(t, session, path,
		`{"type":"tool_outcome","id":"b","message":{"role":"tool","text":"ok","tool_call_id":"b","is_error":false}}`,
		said("assistant", "second"), said("user", "three"),
		`{"type":"context_checkpoint","through":8,"active_from":12,"summary":"earlier work"}`,
		said("assistant", "third"),
	)
	before, err := session.History()
	must(t, err)
	if len(before) == 0 || before[0].Text != "earlier work" {
		t.Fatal(before)
	}
	must(t, session.Close())
	reopened, err := OpenSessionActive(path)
	must(t, err)
	defer testutil.Close(t, reopened)
	after, err := reopened.History()
	must(t, err)
	if !reflect.DeepEqual(after, before) {
		t.Fatal("reopen changed the history")
	}
}

func TestInvalidRecordAfterKeptViewFailsLikeFreshHistory(t *testing.T) {
	session, path := idleSession(t, said("user", "one"))
	_, err := session.History()
	must(t, err)
	appendRecords(t, session, `{"type":"interaction_timing","prompt_id":99,"elapsed_ms":1,"status":"completed"}`)
	_, keptErr := session.History()
	if keptErr == nil || keptErr.Error() != "invalid or duplicate interaction timing" {
		t.Fatal(keptErr)
	}
	copyPath := filepath.Join(t.TempDir(), "Fresh001.jsonl")
	data, err := os.ReadFile(path)
	must(t, err)
	must(t, os.WriteFile(copyPath, data, 0o600))
	fresh, err := OpenSessionComplete(copyPath)
	must(t, err)
	defer testutil.Close(t, fresh)
	_, freshErr := fresh.History()
	if freshErr == nil || freshErr.Error() != keptErr.Error() {
		t.Fatal("fresh error differs", freshErr, keptErr)
	}
}

func TestHistoryImageCacheRejectsReplacedAndMissingFiles(t *testing.T) {
	path := filepath.Join(t.TempDir(), "View0002.jsonl")
	session, err := CreateNewSession(path)
	must(t, err)
	defer testutil.Close(t, session)
	images := filepath.Join(filepath.Dir(path), "View0002", "images")
	must(t, os.MkdirAll(images, 0o700))
	file := filepath.Join(images, "a.png")
	png := []byte("\x89PNG\r\n\x1a\n\x01")
	must(t, os.WriteFile(file, png, 0o600))
	label := SessionImagePrefix + "View0002/a.png"
	image, err := models.NewImagePart("image/png", png, &label)
	must(t, err)
	message := models.UserMessage("look")
	message.Images = []models.ImagePart{image}
	must(t, session.Append(mustJSON(map[string]any{"type": "message", "message": message})))
	readImage := func() []models.ImagePart {
		t.Helper()
		h, err := session.History()
		must(t, err)
		if len(h) != 1 {
			t.Fatal(h)
		}
		return h[0].Images
	}
	first := readImage()
	if len(first) != 1 || first[0].Data != image.Data {
		t.Fatal(first)
	}
	*first[0].Source = "caller mutation"
	if again := readImage(); len(again) != 1 || again[0].Data != first[0].Data || again[0].Source == nil || *again[0].Source != label {
		t.Fatal("cached data changed")
	} else {
		*again[0].Source = "another caller mutation"
	}
	if again := readImage(); len(again) != 1 || *again[0].Source != label {
		t.Fatal("cached source alias escaped")
	}
	must(t, os.WriteFile(file, append(bytes.Clone(png), 2), 0o600))
	if replaced := readImage(); len(replaced) != 1 || replaced[0].Data == first[0].Data {
		t.Fatal("replaced image served from cache")
	}
	must(t, os.Remove(file))
	if missing := readImage(); len(missing) != 0 {
		t.Fatal("missing image served from cache")
	}
	if session.cache.images.bytes != 0 || len(session.cache.images.parts) != 0 {
		t.Fatal("obsolete image data retained")
	}
}

func TestCommittedArchiveTransitionSurvivesReopenWithoutReplay(t *testing.T) {
	records := []jsontext.Value{
		jsontext.Value(`{"type":"session","page_context_version":1}`),
		jsontext.Value(said("user", "OLD_USER")),
		jsontext.Value(`{"type":"message","message":{"role":"assistant","text":"OLD_ASSISTANT","tool_calls":[{"id":"c1","name":"read","arguments":{}}]}}`),
		jsontext.Value(`{"type":"message","message":{"role":"tool","text":"OLD_TOOL","tool_call_id":"c1"}}`),
		jsontext.Value(said("user", "new")),
		jsontext.Value(`{"type":"context_checkpoint","through":2,"active_from":5,"summary":"Required constraints: use safe paths."}`),
		jsontext.Value(said("assistant", "new answer")),
	}
	active, err := Restore(records)
	must(t, err)
	text := string(mustJSON(active))
	for _, old := range []string{"OLD_USER", "OLD_ASSISTANT", "OLD_TOOL"} {
		if strings.Contains(text, old) {
			t.Fatal("archived text entered active history", old)
		}
	}
	if !strings.Contains(text, "Required constraints") || !strings.Contains(text, "new answer") {
		t.Fatal(text)
	}
	pages := IndexPages(records)
	if len(pages) != 2 || pages[0].Archived == nil || !*pages[0].Archived || pages[1].Archived == nil || *pages[1].Archived {
		t.Fatal(pages)
	}
	if !strings.Contains(string(records[1]), "OLD_USER") {
		t.Fatal("source changed")
	}
	again, err := Restore(records)
	must(t, err)
	if !reflect.DeepEqual(again, active) {
		t.Fatal("restore is not repeatable")
	}
	path := filepath.Join(t.TempDir(), "Archive1.jsonl")
	session, err := CreateNewSession(path)
	must(t, err)
	defer testutil.Close(t, session)
	for _, record := range records {
		must(t, session.Append(record))
	}
	before, err := session.History()
	must(t, err)
	if !reflect.DeepEqual(before, active) {
		t.Fatal("durable history differs")
	}
	must(t, session.Close())
	reopened, err := OpenSession(path)
	must(t, err)
	defer testutil.Close(t, reopened)
	after, err := reopened.History()
	must(t, err)
	if !reflect.DeepEqual(after, active) || !reflect.DeepEqual(reopened.Records(), records) {
		t.Fatal("reopen changed history or records")
	}
}

func TestMissingOrInvalidArchiveTransitionDoesNotInventSuccess(t *testing.T) {
	records := []jsontext.Value{jsontext.Value(`{"type":"session"}`), jsontext.Value(said("user", "preserved"))}
	history, err := Restore(records)
	must(t, err)
	pages := IndexPages(records)
	if len(history) != 1 || history[0].Text != "preserved" || len(pages) != 1 || pages[0].Archived != nil {
		t.Fatal(history, pages)
	}
	records = append(records, jsontext.Value(`{"type":"context_checkpoint","through":2,"active_from":2,"summary":"bad"}`))
	if _, err := Restore(records); err == nil {
		t.Fatal("invalid checkpoint accepted")
	}
}
