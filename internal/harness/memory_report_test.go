package harness

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"testing"
)

func TestMemoryReportRecordAccounting(t *testing.T) {
	records := []jsontext.Value{
		mustJSON(map[string]any{"entry": map[string]any{"type": "message", "text": "hello"}}),
		mustJSON(map[string]any{"type": "reasoning"}), mustJSON(map[string]any{"type": "tool_intent"}),
		mustJSON(map[string]any{"type": "tool_outcome"}), mustJSON(map[string]any{"type": "usage"}),
		mustJSON(map[string]any{"type": "context_checkpoint"}), mustJSON(map[string]any{"type": "unknown"}),
	}
	journal := filepath.Join(t.TempDir(), "journal")
	if err := os.WriteFile(journal, []byte("journal bytes"), 0600); err != nil {
		t.Fatal(err)
	}
	report := MemoryReport("session", journal, records, 3)
	for key, want := range map[string]uint64{"messages": 1, "reasoning": 1, "tool_records": 2, "usage_records": 1, "other_records": 2, "journal_bytes": 13} {
		if report[key] != want {
			t.Errorf("%s: %v want %d", key, report[key], want)
		}
	}
	if report["records"] != 7 || report["pages"] != 3 || report["session_id"] != "session" {
		t.Fatal("identity or counts lost")
	}
	var retained uint64
	for _, record := range records {
		retained += uint64(len(record))
	}
	if report["retained_bytes"] != retained {
		t.Fatal("retained byte accounting")
	}
	if _, _, ok := AllocatorTotals(); ok {
		t.Fatal("invented allocator figures")
	}
}

func TestProcessMemoryAndStatusParsing(t *testing.T) {
	if got, ok := statusValue("Name:\ttest\nVmRSS:\t123 kB\n", "VmRSS:"); !ok || got != 123 {
		t.Fatal(got, ok)
	}
	if _, ok := statusValue("VmRSS: invalid", "VmRSS:"); ok {
		t.Fatal("invalid value accepted")
	}
	if _, ok := statusValue("VmRSS: -1 kB", "VmRSS:"); ok {
		t.Fatal("negative value accepted")
	}
	if value, ok := RSSBytes(uint32(os.Getpid())); !ok || value == 0 {
		t.Fatal("RSS unavailable")
	}
	if value, ok := PeakRSSBytes(uint32(os.Getpid())); !ok || value == 0 {
		t.Fatal("peak RSS unavailable")
	}
	if value, ok := ParentPID(); !ok || value != uint32(os.Getppid()) {
		t.Fatal("wrong parent PID")
	}
}
