package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"math"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

func TestMemoryReportByteClasses(t *testing.T) {
	record := func(entry string) jsontext.Value { return jsontext.Value(`{"version":1,"entry":` + entry + `}`) }
	records := []jsontext.Value{
		record(`{"type":"message","message":{"role":"user","text":"hello"}}`),
		record(`{"type":"reasoning","text":"think"}`), record(`{"type":"tool_intent"}`),
		record(`{"type":"tool_outcome"}`), record(`{"type":"usage"}`), record(`{"type":"model"}`),
	}
	journal := filepath.Join(t.TempDir(), "session.jsonl")
	must(t, os.WriteFile(journal, []byte("{}\n"), 0o600))
	report := MemoryReport("session", journal, records, 3)
	for key, floor := range map[string]uint64{"message_bytes": 5, "reasoning_bytes": 5, "tool_bytes": 0,
		"usage_bytes": 0, "other_bytes": 0, "retained_bytes": 0, "in_memory_bytes": 0} {
		if value, ok := report[key].(uint64); !ok || value <= floor {
			t.Error(key, report[key])
		}
	}
	if _, ok := report["untracked_bytes"].(uint64); !ok || report["journal_bytes"] != uint64(3) {
		t.Error(report["untracked_bytes"], report["journal_bytes"])
	}
}

func TestMemorySizes(t *testing.T) {
	nested := []any{map[string]any{"text": `héllo "quoted"`, "data": strings.Repeat("x", 5000)}}
	data, err := json.Marshal(nested)
	must(t, err)
	if SerializedLen([]any{}) != 2 || SerializedLen(nested) != len(data) || SerializedLen(make(chan int)) != 0 {
		t.Error("serialized length")
	}
	record := map[string]any{"entry": map[string]any{"text": strings.Repeat("x", 1000)}}
	if got := valueHeapBytes(record); got <= uint64(SerializedLen(record)) {
		t.Error("the parsed form is larger than its text", got)
	}
	for _, value := range []any{nil, 7.0, []any{}} {
		if valueHeapBytes(value) != 0 {
			t.Error(value)
		}
	}
}

func TestMemoryOfAProcessAndTrimming(t *testing.T) {
	if _, ok := RSSKiB(math.MaxUint32); ok {
		t.Error("RSS of no process")
	}
	if _, ok := PeakRSSKiB(math.MaxUint32); ok {
		t.Error("peak of no process")
	}
	if _, ok := PeakRSSBytes(math.MaxUint32); ok {
		t.Error("peak bytes of no process")
	}
	var last atomic.Uint64
	if !ReleaseFreeMemoryThrottled(&last, 10*time.Second) {
		t.Fatal("the first call did not trim")
	}
	for step := range time.Duration(9) {
		if ReleaseFreeMemoryThrottled(&last, 10*time.Second+(step+1)*100*time.Millisecond) {
			t.Error("a second trim in the window", step)
		}
	}
	if !ReleaseFreeMemoryThrottled(&last, 20*time.Second) {
		t.Error("no trim after the window")
	}
	live := strings.Repeat("record", 1024)
	ReleaseFreeMemory()
	if live != strings.Repeat("record", 1024) {
		t.Error("live data changed")
	}
}
