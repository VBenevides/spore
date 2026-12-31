package protocol

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"runtime/pprof"
	"strings"
	"testing"
)

// This opt-in fixture measures the transcript, not a running terminal process.
func TestPerformanceFinishedTranscriptHeap(t *testing.T) {
	directory := os.Getenv("SPORE_PERF_HEAP_DIR")
	if directory == "" {
		t.Skip("set SPORE_PERF_HEAP_DIR to a new private output directory")
	}
	if err := os.Mkdir(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	texts := make([]string, 40)
	for index := range texts {
		texts[index] = fmt.Sprintf("%d ", index) + strings.Repeat("x", 40*1024)
	}
	runtime.GC()
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	var transcript Transcript
	for index, text := range texts {
		transcript.Finish(fmt.Sprint(index), text)
	}
	runtime.GC()
	runtime.ReadMemStats(&after)
	samples := map[string]any{"before_heap_bytes": before.HeapAlloc, "finished_heap_bytes": after.HeapAlloc, "payload_bytes": 40 * 40 * 1024, "turns": len(texts), "forced_collection": true}
	encoded, err := json.Marshal(samples, json.Deterministic(true))
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(directory, "finished.json"), encoded, 0o600); err != nil {
		t.Fatal(err)
	}
	file, err := os.OpenFile(filepath.Join(directory, "finished.heap"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	writeErr := pprof.WriteHeapProfile(file)
	closeErr := file.Close()
	if writeErr != nil {
		t.Fatal(writeErr)
	}
	if closeErr != nil {
		t.Fatal(closeErr)
	}
	runtime.KeepAlive(texts)
	runtime.KeepAlive(transcript)
}
