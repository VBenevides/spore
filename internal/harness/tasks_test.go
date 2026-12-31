package harness

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func taskChange(t *testing.T, text string) protocol.TaskChange {
	t.Helper()
	var change protocol.TaskChange
	if err := protocol.Decode([]byte(text), &change); err != nil {
		t.Fatal(err)
	}
	return change
}
func initialTaskUpdate(t *testing.T) protocol.TaskUpdate {
	return protocol.TaskUpdate{Session: "s", Change: taskChange(t, `{"op":"init","phases":[{"name":"first","tasks":["task one","task two"]},{"name":"second","tasks":["task three"]}]}`)}
}
func TestTasksDurableIdempotentUpdatesAndWatches(t *testing.T) {
	root := t.TempDir()
	tasks, err := OpenTasks(root, "s")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { testutil.Close(t, tasks) }()
	watch := tasks.Subscribe()
	defer watch.Close()
	if board := <-watch.Values; board.Revision != 0 || len(board.Phases) != 0 {
		t.Fatal(board)
	}
	update := initialTaskUpdate(t)
	first, err := tasks.Update(update)
	if err != nil {
		t.Fatal(err)
	}
	if first.Revision != 1 || first.Phases[0].Tasks[0].Status != protocol.TaskActive {
		t.Fatal(first)
	}
	duplicate, err := tasks.Update(update)
	if err != nil || !jsonEqual(mustJSON(duplicate), mustJSON(first)) {
		t.Fatal("retry is not idempotent", err)
	}
	// Mutating returned or watched slices must not alter durable or live state.
	first.Phases[0].Tasks[0].Title = "mutated"
	event := <-watch.Values
	event.Phases[0].Tasks[0].Title = "mutated event"
	live, err := tasks.Read("s")
	if err != nil || live.Phases[0].Tasks[0].Title != "task one" {
		t.Fatal("board escaped ownership")
	}
	if err := tasks.Close(); err != nil {
		t.Fatal(err)
	}
	tasks, err = OpenTasks(root, "s")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tasks.Update(update); err != nil {
		t.Fatal("retry receipt did not survive reopen", err)
	}
	second, err := tasks.Update(protocol.TaskUpdate{Session: "s", Revision: 1, Change: taskChange(t, `{"op":"complete","task":"task one","evidence":"go test passed"}`)})
	if err != nil {
		t.Fatal(err)
	}
	if second.Revision != 2 || second.Phases[0].Tasks[0].Evidence == nil {
		t.Fatal("completion evidence lost")
	}
	if _, err := tasks.Update(protocol.TaskUpdate{Session: "s", Revision: 0, Change: taskChange(t, `{"op":"start","task":"task two"}`)}); err == nil {
		t.Fatal("stale update accepted")
	}
	if _, err := tasks.Read("other"); err == nil {
		t.Fatal("stale session accepted")
	}
	if err := tasks.Select("other"); err != nil {
		t.Fatal(err)
	}
	if _, err := tasks.Read("s"); err == nil {
		t.Fatal("selection did not change identity")
	}
	if err := tasks.Select("s"); err != nil {
		t.Fatal(err)
	}
	if board, err := tasks.Read("s"); err != nil || board.Revision != 2 {
		t.Fatal("selection lost board")
	}
}
func TestTasksLockModesAndFailClosedStorage(t *testing.T) {
	root := t.TempDir()
	tasks, err := OpenTasks(root, "s")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := OpenTasks(root, "s"); err == nil {
		t.Fatal("concurrent writer acquired task lock")
	}
	if _, err := tasks.Update(initialTaskUpdate(t)); err != nil {
		t.Fatal(err)
	}
	directory := filepath.Join(root, "tasks", "s")
	for _, path := range []string{directory, filepath.Join(directory, "lock"), filepath.Join(directory, "board.json")} {
		info, err := os.Lstat(path)
		if err != nil || info.Mode().Perm()&0077 != 0 {
			t.Fatal("task storage not private")
		}
	}
	moved := directory + ".moved"
	if err := os.Rename(directory, moved); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(directory, 0700); err != nil {
		t.Fatal(err)
	}
	if _, err := tasks.Update(protocol.TaskUpdate{Session: "s", Revision: 1, Change: taskChange(t, `{"op":"complete","task":"task one","evidence":"test"}`)}); err == nil {
		t.Fatal("replaced directory accepted")
	}
	if _, err := tasks.Read("s"); err == nil {
		t.Fatal("failed save did not poison live view")
	}
	if _, err := tasks.Update(initialTaskUpdate(t)); err == nil {
		t.Fatal("updates continued after failed save")
	}
	testutil.Close(t, tasks)
	if err := os.Remove(directory); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(moved, directory); err != nil {
		t.Fatal(err)
	}
	reopened, err := OpenTasks(root, "s")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reopened)
	if board, err := reopened.Read("s"); err != nil || board.Revision != 1 {
		t.Fatal("failed write changed durable board")
	}
}
func TestTasksRejectUnsafeFilesAndMalformedState(t *testing.T) {
	for _, kind := range []string{"symlink directory", "symlink board", "public board", "bad receipt", "unknown field", "oversized board", "bad identity", "symlink lock"} {
		t.Run(kind, func(t *testing.T) {
			root := t.TempDir()
			tasks, err := OpenTasks(root, "s")
			if err != nil {
				t.Fatal(err)
			}
			if _, err := tasks.Update(initialTaskUpdate(t)); err != nil {
				t.Fatal(err)
			}
			testutil.Close(t, tasks)
			directory := filepath.Join(root, "tasks", "s")
			path := filepath.Join(directory, "board.json")
			switch kind {
			case "symlink directory":
				moved := directory + ".moved"
				if err := os.Rename(directory, moved); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(moved, directory); err != nil {
					t.Fatal(err)
				}
			case "symlink board", "symlink lock":
				if kind == "symlink lock" {
					path = filepath.Join(directory, "lock")
				}
				target := path + ".target"
				if err := os.Rename(path, target); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(target, path); err != nil {
					t.Fatal(err)
				}
			case "public board":
				if err := os.Chmod(path, 0644); err != nil {
					t.Fatal(err)
				}
			case "oversized board":
				file, err := os.OpenFile(path, os.O_WRONLY, 0)
				if err != nil {
					t.Fatal(err)
				}
				if err := file.Truncate(maxTaskBoardBytes + 1); err != nil {
					t.Fatal(err)
				}
				testutil.Close(t, file)
			default:
				data, err := os.ReadFile(path)
				if err != nil {
					t.Fatal(err)
				}
				var saved map[string]any
				if err := json.Unmarshal(data, &saved); err != nil {
					t.Fatal(err)
				}
				switch kind {
				case "bad receipt":
					saved["previous"] = []any{999, "invalid"}
				case "unknown field":
					saved["secret_value"] = true
				case "bad identity":
					saved["board"].(map[string]any)["session_id"] = "other"
				}
				if err := os.WriteFile(path, mustJSON(saved), 0600); err != nil {
					t.Fatal(err)
				}
			}
			if opened, err := OpenTasks(root, "s"); err == nil {
				testutil.Close(t, opened)
				t.Fatal("unsafe task state accepted")
			}
		})
	}
}
func TestTaskToolStrictCancellationAndConcurrentReads(t *testing.T) {
	tasks, err := OpenTasks(t.TempDir(), "s")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, tasks)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := tasks.Execute(ctx, jsontext.Value(`{"session":"s"}`), nil); !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatal(err)
	}
	for _, input := range []string{`{"session":"s","revision":0}`, `{"session":"s","authority":true}`, `{"session":"s","change":{"op":"start","task":"x"}}`} {
		if _, err := tasks.Execute(context.Background(), jsontext.Value(input), nil); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal("invalid task tool args accepted", err)
		}
	}
	var workers sync.WaitGroup
	for range 10 {
		workers.Go(func() {
			if _, err := tasks.Read("s"); err != nil {
				t.Error(err)
			}
			subscription := tasks.Subscribe()
			<-subscription.Values
			subscription.Close()
		})
	}
	workers.Wait()
	if _, err := tasks.Execute(context.Background(), jsontext.Value(`{"session":"s","revision":0,"change":{"op":"init","phases":[{"name":"p","tasks":["t"]}]}}`), nil); err != nil {
		t.Fatal(err)
	}
}
