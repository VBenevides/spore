package harness

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"runtime"
	"runtime/pprof"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// TestPerformanceRetainedHeap is opt-in instrumentation, not a release metric.
// Each sample forces a collection to separate live objects from unused heap.
func TestPerformanceRetainedHeap(t *testing.T) {
	directory := os.Getenv("SPORE_PERF_HEAP_DIR")
	if directory == "" {
		t.Skip("set SPORE_PERF_HEAP_DIR to a new private output directory")
	}
	must(t, os.Mkdir(directory, 0o700))
	for _, fixture := range performanceFixtures {
		t.Run(fixture.name, func(t *testing.T) {
			path := performanceJournal(t, fixture)
			var samples []map[string]any
			measure := func(stage string, roots ...any) {
				runtime.GC()
				var memory runtime.MemStats
				runtime.ReadMemStats(&memory)
				rss, rssOK := RSSKiB(uint32(os.Getpid()))
				sample := map[string]any{"stage": stage, "heap_alloc_bytes": memory.HeapAlloc, "heap_inuse_bytes": memory.HeapInuse, "heap_idle_bytes": memory.HeapIdle, "heap_released_bytes": memory.HeapReleased, "stack_inuse_bytes": memory.StackInuse, "total_alloc_bytes": memory.TotalAlloc, "gc_count": memory.NumGC, "forced_gc_count": memory.NumForcedGC, "gc_pause_ns": memory.PauseTotalNs, "gc_cpu_fraction": memory.GCCPUFraction, "rss_kib": rss, "rss_available": rssOK}
				samples = append(samples, sample)
				file, err := os.OpenFile(filepath.Join(directory, fixture.name+"-"+stage+".heap"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
				must(t, err)
				writeErr := pprof.WriteHeapProfile(file)
				closeErr := file.Close()
				must(t, writeErr)
				must(t, closeErr)
				runtime.KeepAlive(roots)
			}
			measure("baseline")
			session, err := OpenSessionActive(path)
			must(t, err)
			t.Cleanup(func() {
				if session != nil {
					testutil.Close(t, session)
				}
			})
			measure("records", session)
			history, err := session.History()
			must(t, err)
			measure("history", session, history)
			app := &Application{}
			app.replaceHistoryLocked(history)
			app.historyByteCountLocked()
			measure("application", session, app)
			must(t, session.Close())
			measure("closed", session, app)
			session = nil
			app.replaceHistoryLocked(nil)
			measure("released", app)
			encoded, err := json.Marshal(samples, json.Deterministic(true))
			must(t, err)
			must(t, os.WriteFile(filepath.Join(directory, fixture.name+".json"), encoded, 0o600))
		})
	}
}
