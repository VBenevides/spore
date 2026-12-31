package agent

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

// The cases and answers come from the Rust crate. AGENT_CASES selects a larger
// set.
func TestCheckpointOracle(t *testing.T) {
	path := "testdata/checkpoints.jsonl"
	if other := os.Getenv("AGENT_CASES"); other != "" {
		path = other
	}
	file, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	scanner := bufio.NewScanner(file)
	scanner.Buffer(nil, 1<<24)
	count, failures := 0, 0
	for scanner.Scan() {
		var line struct {
			In      map[string]jsontext.Value `json:"in"`
			Out     map[string]jsontext.Value `json:"out"`
			History string                    `json:"history_json"`
		}
		if err := json.Unmarshal(scanner.Bytes(), &line); err != nil {
			t.Fatal(err)
		}
		var records []jsontext.Value
		if err := json.Unmarshal(line.In["records"], &records); err != nil {
			t.Fatal(err)
		}
		history, ok := decodeMessages(line.In["history"])
		next, ok2 := decodeMessages(line.In["next"])
		if !ok || !ok2 {
			t.Fatal("messages")
		}
		count++
		var transition any
		checkpoint, err := CheckpointTransition(records, history, next)
		switch {
		case err != nil:
			transition = map[string]string{"error": err.Error()}
		case checkpoint != nil:
			transition = map[string]any{
				"through": checkpoint.Through, "active_from": checkpoint.ActiveFrom,
				"summary": checkpoint.Summary, "preserved_users": nullable(checkpoint.PreservedUsers),
			}
		}
		got := map[string]any{
			"transition": transition,
			"loaded":     LoadedCompactionHistory(records, history),
			"complete":   CompleteContextGroups(history),
		}
		for name, value := range got {
			want := line.Out[name].Clone()
			if err := want.Canonicalize(); err != nil {
				t.Fatal(err)
			}
			have := mustEncode(value)
			if err := have.Canonicalize(); err != nil {
				t.Fatal(err)
			}
			if string(have) != string(want) {
				if failures++; failures <= 3 {
					t.Errorf("case %d %s: got %s want %s", count, name, have, want)
				}
			}
		}
		if data := historyJSON(history); string(data) != line.History {
			if failures++; failures <= 3 {
				t.Errorf("case %d history: got %s want %s", count, data, line.History)
			}
		}
	}
	if scanner.Err() != nil || count == 0 || failures > 0 {
		t.Error(count, failures, scanner.Err())
	}
}

func TestComposition(t *testing.T) {
	var composition Composition
	if err := protocol.Decode([]byte(`{"preset":"pi-native","tools":"spore-native","system_prompt":null,"pi_sdk":null}`), &composition); err != nil {
		t.Fatal(err)
	}
	if composition.Source("tool_output") != SourceRegular || composition.Source("context") != SourceSlim || !composition.UsesSlim() {
		t.Error(composition)
	}
	if protocol.Decode([]byte(`{"other":1}`), &Composition{}) == nil || protocol.Decode([]byte(`{"preset":"x"}`), &Composition{}) == nil {
		t.Error("accepted")
	}
	history := []models.Message{models.UserMessage("p")}
	identity := func(model, context string) jsontext.Value {
		return mustEncode(map[string]any{"composition": map[string]any{"preset": context, "spore_version": model}, "model": model})
	}
	record, err := sessionCheckpoint(jsontext.Value(`{"header":{"type":"session"},"entries":[{"type":"compaction"}]}`), history, identity("a", "pi-native"))
	if err != nil {
		t.Fatal(err)
	}
	entries, count := sessionState([]jsontext.Value{record}, history, identity("b", "spore-slim"))
	if len(entries) != 2 || count != 1 {
		t.Error("another model keeps the projection", entries, count)
	}
	for _, changed := range [][]models.Message{{}, {models.UserMessage("q")}} {
		if entries, _ := sessionState([]jsontext.Value{record}, changed, identity("a", "pi-native")); entries != nil {
			t.Error("changed history", entries)
		}
	}
	if entries, _ := sessionState([]jsontext.Value{record}, history, identity("a", "spore-regular")); entries != nil {
		t.Error("changed composition")
	}
	if _, err := sessionCheckpoint(jsontext.Value(`{}`), history, nil); err == nil {
		t.Error("no entries")
	}
}

func TestSessionError(t *testing.T) {
	for err, want := range map[error]string{
		models.ErrContextLimit: "context window exceeded",
		models.ErrEmptyReply:   "provider returned an empty response",
		&models.Error{Kind: models.RetryExhausted, Source: models.ErrIdleTimeout}: "temporary server error",
		&models.Error{Kind: models.IncompleteToolCall}:                            "",
		models.ErrCancelled: "",
		os.ErrNotExist:      "",
	} {
		if got := sessionError(err); got != want {
			t.Error(err, got)
		}
	}
}
