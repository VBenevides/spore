package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestTasksMatchRustAndReadEachOthersBoards(t *testing.T) {
	oracle := startHarnessOracle(t)
	goRoot, rustRoot := t.TempDir(), t.TempDir()
	initial := initialTaskUpdate(t)
	changes := []protocol.TaskUpdate{initial, initial,
		{Session: "s", Revision: 1, Change: taskChange(t, `{"op":"complete","task":"task one","evidence":"test verified 🙂"}`)},
		{Session: "s", Revision: 2, Change: taskChange(t, `{"op":"append","phase":"second","tasks":["task four"]}`)},
		{Session: "s", Revision: 3, Change: taskChange(t, `{"op":"start","task":"task three"}`)},
		{Session: "s", Revision: 4, Change: taskChange(t, `{"op":"drop","task":"task two","reason":"duplicate"}`)},
		{Session: "s", Revision: 5, Change: taskChange(t, `{"op":"complete","task":"task three","evidence":"done"}`)},
	}
	expected := oracle.exchange(t, map[string]any{"op": "tasksteps", "root": rustRoot, "session": "s", "updates": changes})
	tasks, err := OpenTasks(goRoot, "s")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, tasks)
	board, err := tasks.Read("s")
	if err != nil {
		t.Fatal(err)
	}
	results := []any{map[string]any{"board": board, "error": nil}}
	for _, update := range changes {
		board, err := tasks.Update(update)
		if err != nil {
			results = append(results, map[string]any{"board": nil, "error": err.Error()})
		} else {
			results = append(results, map[string]any{"board": board, "error": nil})
		}
	}
	data, err := os.ReadFile(filepath.Join(goRoot, "tasks", "s", "board.json"))
	if err != nil {
		t.Fatal(err)
	}
	got := mustJSON(map[string]any{"results": results, "saved": jsontext.Value(data)})
	if !jsonEqual(got, expected) {
		t.Fatalf("Go task results %s Rust %s", got, expected)
	}
	if err := tasks.Close(); err != nil {
		t.Fatal(err)
	}
	// Rust reads Go's receipt and recognizes its last update as an exact retry.
	response := oracle.exchange(t, map[string]any{"op": "tasksteps", "root": goRoot, "session": "s", "updates": changes[len(changes)-1:]})
	var retry struct {
		Results []struct {
			Board protocol.TaskBoard `json:"board"`
			Error *string            `json:"error"`
		} `json:"results"`
	}
	if err := json.Unmarshal(response, &retry); err != nil {
		t.Fatal(err)
	}
	if len(retry.Results) != 2 || retry.Results[1].Error != nil || retry.Results[1].Board.Revision != 6 {
		t.Fatalf("Rust could not retry Go receipt: %s", response)
	}
	rustBoard, err := OpenTasks(rustRoot, "s")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, rustBoard)
	if board, err := rustBoard.Update(changes[len(changes)-1]); err != nil || board.Revision != 6 {
		t.Fatal("Go could not retry Rust receipt", err)
	}
}
