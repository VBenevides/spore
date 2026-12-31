package harness

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"runtime"
	"runtime/debug"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

type heapMeasurement struct {
	baseline uint64
	retained uint64
	peak     uint64
}

// measureHeap samples live heap bytes while run executes. Fixtures are built
// before the baseline so only the operation is measured.
func measureHeap(run func()) heapMeasurement {
	previous := debug.SetGCPercent(10)
	defer debug.SetGCPercent(previous)
	runtime.GC()
	var start runtime.MemStats
	runtime.ReadMemStats(&start)
	peak := start.HeapAlloc
	done := make(chan struct{})
	var waiter sync.WaitGroup
	waiter.Add(1)
	go func() {
		defer waiter.Done()
		ticker := time.NewTicker(time.Millisecond)
		defer ticker.Stop()
		for {
			select {
			case <-done:
				return
			case <-ticker.C:
				var sample runtime.MemStats
				runtime.ReadMemStats(&sample)
				if sample.HeapAlloc > peak {
					peak = sample.HeapAlloc
				}
			}
		}
	}()
	run()
	close(done)
	waiter.Wait()
	runtime.GC()
	var end runtime.MemStats
	runtime.ReadMemStats(&end)
	return heapMeasurement{baseline: start.HeapAlloc, retained: end.HeapAlloc, peak: peak}
}

func writeLargeJournal(t *testing.T, path string, records, filler int) int64 {
	t.Helper()
	text := strings.Repeat("x", filler)
	var builder strings.Builder
	for index := 1; index <= records; index++ {
		entry := map[string]any{
			"type":    "message",
			"message": map[string]any{"role": "user", "text": strings.Join([]string{itoa(index), text}, " ")},
		}
		data, err := protocol.Encode(entry)
		if err != nil {
			t.Fatal(err)
		}
		line, err := encodeJournalLine(index, data)
		if err != nil {
			t.Fatal(err)
		}
		builder.Write(line)
	}
	if err := os.WriteFile(path, []byte(builder.String()), 0o600); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	return info.Size()
}

func itoa(value int) string {
	if value == 0 {
		return "0"
	}
	var digits [20]byte
	position := len(digits)
	for value > 0 {
		position--
		digits[position] = byte('0' + value%10)
		value /= 10
	}
	return string(digits[position:])
}

func TestMemoryLargeJournalOpenKeepsOneCopy(t *testing.T) {
	root := t.TempDir()
	path := filepath.Join(root, "Peak0001.jsonl")
	size := writeLargeJournal(t, path, 1200, 10*1024)
	if size < 8*1024*1024 {
		t.Fatalf("fixture is too small: %d", size)
	}
	var session *Session
	measurement := measureHeap(func() {
		opened, err := OpenSessionComplete(path)
		if err != nil {
			t.Fatal(err)
		}
		session = opened
	})
	if session.RecordCount() != 1200 {
		t.Fatalf("records = %d", session.RecordCount())
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	extra := uint64(0)
	if measurement.peak > measurement.retained {
		extra = measurement.peak - measurement.retained
	}
	t.Logf("journal size=%d retained=%d peak=%d extra=%d", size, measurement.retained, measurement.peak, extra)
	if extra >= 4*1024*1024 {
		t.Fatalf("opening a %d byte journal allocated an extra %d bytes above its %d retained bytes", size, extra, measurement.retained)
	}
}

func messageEntry(kind string, message models.Message) jsontext.Value {
	body := map[string]any{"type": kind, "message": message}
	if kind == "tool_outcome" && message.ToolCallID != nil {
		body["id"] = *message.ToolCallID
	}
	data, err := protocol.Encode(body)
	if err != nil {
		panic(err)
	}
	return data
}

func buildIdleFixture(t *testing.T, state string) string {
	t.Helper()
	if err := EnsureLayout(state); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(SessionsDir(state), "Big00001.jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	header := jsonTextValue(map[string]any{"type": "session", "workspace": "/work", "page_context_version": 1})
	if err := session.Append(header); err != nil {
		t.Fatal(err)
	}
	users := make([]models.Message, 0, 400)
	for index := 0; index < 400; index++ {
		call := "call" + itoa(index)
		user := models.Message{Role: "user", Text: "question " + itoa(index)}
		users = append(users, user)
		if err := session.Append(messageEntry("message", user)); err != nil {
			t.Fatal(err)
		}
		request := models.Message{Role: "assistant", Text: "working", ToolCalls: []models.ToolCall{{ID: call, Name: "bash", Arguments: jsontext.Value(`{"command":"true"}`)}}}
		if err := session.Append(messageEntry("message", request)); err != nil {
			t.Fatal(err)
		}
		if err := session.Append(jsonTextValue(map[string]any{"type": "tool_intent", "id": call, "name": "bash"})); err != nil {
			t.Fatal(err)
		}
		outcome := models.Message{Role: "tool", Text: strings.Repeat("x", 100_000), ToolCallID: &call}
		if err := session.Append(messageEntry("tool_outcome", outcome)); err != nil {
			t.Fatal(err)
		}
		answer := models.Message{Role: "assistant", Text: "answer"}
		if err := session.Append(messageEntry("message", answer)); err != nil {
			t.Fatal(err)
		}
	}
	history, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	next := []models.Message{{Role: "assistant", Text: "Summary"}}
	next = append(next, users...)
	next = append(next, history[len(history)-1])
	checkpoint, err := agent.CheckpointTransition(session.Records(), history, next)
	if err != nil || checkpoint == nil {
		t.Fatalf("checkpoint = %v, %v", checkpoint, err)
	}
	checkpointEntry := jsonTextValue(map[string]any{
		"type": "context_checkpoint", "through": checkpoint.Through, "active_from": checkpoint.ActiveFrom,
		"summary": checkpoint.Summary, "preserved_users": checkpoint.PreservedUsers,
	})
	if err := session.Append(checkpointEntry); err != nil {
		t.Fatal(err)
	}
	if err := session.Append(messageEntry("message", models.Message{Role: "user", Text: "live"})); err != nil {
		t.Fatal(err)
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if info.Size() < 38*1024*1024 {
		t.Fatalf("fixture is too small: %d", info.Size())
	}
	return path
}

func TestMemoryIdleCleanupStaysBounded(t *testing.T) {
	root := t.TempDir()
	state := filepath.Join(root, "state")
	buildIdleFixture(t, state)
	size := uint64(0)
	if info, err := os.Stat(filepath.Join(SessionsDir(state), "Big00001.jsonl")); err == nil {
		size = uint64(info.Size())
	}
	var report StorageReport
	measurement := measureHeap(func() {
		report = Clean(state, StoragePolicy{SessionHours: 0, ArchivedToolBytes: 32 * 1024}, nil)
	})
	t.Logf("journal size=%d retained=%d peak=%d report=%+v", size, measurement.retained, measurement.peak, report)
	if report.ToolsPruned != 400 {
		t.Fatalf("tools pruned = %d, report = %+v", report.ToolsPruned, report)
	}
	growth := referenceGrowth(measurement)
	if growth >= 20*1024*1024 {
		t.Fatalf("cleanup of a %d byte journal grew the heap by %d bytes", size, growth)
	}
}

func referenceGrowth(measurement heapMeasurement) uint64 {
	if measurement.peak > measurement.baseline {
		return measurement.peak - measurement.baseline
	}
	return 0
}
