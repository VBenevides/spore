package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"reflect"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func metadataError(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

func compareClassificationRead(t testing.TB, records []jsontext.Value) {
	t.Helper()
	// unprojected reads every record in full.
	unprojected := func() *parsedRecords {
		full := parseSessionRecords(records)
		full.metadata = records
		return full
	}
	metadata := classificationRecords(records)
	got, gotErr := restoreWithMetadata(parseSessionRecords(records), nil)
	want, wantErr := restoreWithMetadata(unprojected(), nil)
	if metadataError(gotErr) != metadataError(wantErr) || !reflect.DeepEqual(got, want) {
		t.Fatalf("restore differs: got %v want %v", gotErr, wantErr)
	}
	gotErr = validateNonCheckpointWithMetadata(parseSessionRecords(records))
	wantErr = validateNonCheckpointWithMetadata(unprojected())
	if metadataError(gotErr) != metadataError(wantErr) {
		t.Fatalf("validation differs: got %v want %v", gotErr, wantErr)
	}
	if !reflect.DeepEqual(indexPagesWithMetadata(parseSessionRecords(records), nil), indexPagesWithMetadata(unprojected(), nil)) {
		t.Fatal("page metadata differs")
	}
	if !reflect.DeepEqual(PageBounds(metadata), PageBounds(records)) {
		t.Fatal("page bounds differ")
	}
	gotTimers, gotErr := pageTimers(records, metadata)
	wantTimers, wantErr := pageTimers(records, records)
	if metadataError(gotErr) != metadataError(wantErr) || !reflect.DeepEqual(gotTimers, wantTimers) {
		t.Fatalf("page timers differ: got %v want %v", gotErr, wantErr)
	}
}

func TestClassificationReadMatchesUnprojectedRules(t *testing.T) {
	cases := []string{
		said("assistant", strings.Repeat("界 e\u0301 👩‍💻 \t\n", 1000)),
		`{"type":"message","message":{"role":"assistant","text":"reply","provider_data":{"opaque":[1e-7,null,"data"]}}}`,
		`{"type":"message","message":{"role":"assistant","text":"call","tool_calls":[{"id":"c1","name":"read","arguments":{"path":"file"}}]}}`,
		`{"type":"tool_outcome","id":"c1","message":{"role":"tool","text":"done","tool_call_id":"c1"}}`,
		`{"type":"message","role":"user","message":{"role":"","text":"empty"}}`,
		`{"type":"message","role":"user","message":{"text":"missing role"}}`,
		`{"type":"message","message":{"role":"user","text":null}}`,
		`{"type":"message","message":{"role":"assistant","text":"bad","images":[{"media_type":"image/png","data":"invalid"}]}}`,
		`{"type":"message","type":"message","message":{"role":"user","text":"duplicate"}}`,
		`{"type":"message","message":{"role":"user","role":"user","text":"duplicate"}}`,
		`{"type":"message","message":{"role":"user","text":"bad","extra":[1,]}}`,
		`{"type":"btw_message","prompt":"side","reply":"answer"}`,
		`{"type":"page_favorite","prompt_id":2,"favorite":true}`,
		`{"type":"usage","usage":{"input_tokens":7,"output_tokens":3,"cache_read_tokens":2}}`,
		`{"type":"usage","source":"compaction","usage":{"input_tokens":9,"output_tokens":4}}`,
		`{"type":"interaction_timing","prompt_id":2,"elapsed_ms":1,"status":"completed"}`,
		`{"type":"prompt_withdrawn","prompt_id":2}`,
		`{"type":"context_checkpoint","through":2,"active_from":3,"summary":"facts"}`,
		`{"type":"context_checkpoint_reset"}`,
		`{"type":"unknown","provider":{"opaque":"value"}}`,
		`[]`, `null`, `{}`, `{"type":"message"}`,
	}
	for _, entry := range cases {
		records := []jsontext.Value{jsontext.Value(`{"type":"session","page_context_version":1}`), jsontext.Value(said("user", "prompt")), jsontext.Value(entry)}
		compareClassificationRead(t, records)
	}
	compareClassificationRead(t, nil)
}

func TestClassificationKeysAreSmallAndControlRecordsStayOriginal(t *testing.T) {
	original := []jsontext.Value{jsontext.Value(said("user", strings.Repeat("x", 1024*1024))), jsontext.Value(`{"type":"usage","input_tokens":1,"opaque":"unchanged"}`)}
	metadata := classificationRecords(original)
	if len(metadata[0]) > 100 || bytes.Contains(metadata[0], []byte(strings.Repeat("x", 100))) {
		t.Fatal("classification retained payload")
	}
	if &metadata[1][0] != &original[1][0] {
		t.Fatal("control record was copied or rewritten")
	}
	if &metadata[0][0] == &original[0][0] {
		t.Fatal("message was not classified")
	}
	before := IndexPages(original)
	replacement := bytes.Replace(original[0], []byte(`"role":"user"`), []byte(`"role":"tool"`), 1)
	copy(original[0], replacement)
	if len(before) != 1 || len(IndexPages(original)) != 0 {
		t.Fatal("mutable input reused stale classification")
	}
}

func TestClassificationConcurrentReaders(t *testing.T) {
	records := []jsontext.Value{jsontext.Value(said("user", "prompt")), messageEntry("message", models.AssistantText(strings.Repeat("界", 1000)))}
	var workers sync.WaitGroup
	for range 4 {
		workers.Go(func() {
			for range 30 {
				history, err := Restore(records)
				if err != nil || len(history) != 2 || len(IndexPages(records)) != 1 {
					t.Error("concurrent classification changed results", err)
					return
				}
			}
		})
	}
	workers.Wait()
}

func FuzzClassificationMatchesUnprojectedReads(f *testing.F) {
	for _, seed := range []string{said("assistant", "answer"), `{"type":"message","message":{"role":"user","text":"x"}}`, `{"type":"page_favorite","prompt_id":2,"favorite":true}`, `{"type":"message","message":{"role":"user","text":null}}`, `[]`} {
		f.Add([]byte(seed))
	}
	f.Fuzz(func(t *testing.T, data []byte) {
		if len(data) > 64*1024 {
			t.Skip()
		}
		records := []jsontext.Value{jsontext.Value(`{"type":"session","page_context_version":1}`), jsontext.Value(said("user", "prompt")), jsontext.Value(data)}
		compareClassificationRead(t, records)
	})
}
