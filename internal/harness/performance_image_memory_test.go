package harness

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"runtime"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestPerformanceRetainedImageHeap(t *testing.T) {
	directory := os.Getenv("SPORE_PERF_HEAP_DIR")
	if directory == "" {
		t.Skip("set SPORE_PERF_HEAP_DIR to a new private output directory")
	}
	must(t, os.Mkdir(directory, 0o700))
	path := filepath.Join(t.TempDir(), "Retain01.jsonl")
	session, err := CreateNewSession(path)
	must(t, err)
	defer testutil.Close(t, session)
	imageDirectory := filepath.Join(filepath.Dir(path), "Retain01", "images")
	must(t, os.MkdirAll(imageDirectory, 0o700))
	file := filepath.Join(imageDirectory, "a.png")
	data := make([]byte, 1024*1024)
	copy(data, []byte("\x89PNG\r\n\x1a\n"))
	must(t, os.WriteFile(file, data, 0o600))
	source := SessionImagePrefix + "Retain01/a.png"
	part, err := models.NewImagePart("image/png", data, &source)
	must(t, err)
	message := models.UserMessage("synthetic image")
	message.Images = []models.ImagePart{part}
	must(t, session.Append(messageEntry("message", message)))
	var samples []map[string]any
	measure := func(stage string) {
		runtime.GC()
		var memory runtime.MemStats
		runtime.ReadMemStats(&memory)
		samples = append(samples, map[string]any{"stage": stage, "heap_alloc_bytes": memory.HeapAlloc, "cached_base64_bytes": session.cache.images.bytes, "cache_entries": len(session.cache.images.parts)})
	}
	measure("baseline")
	_, err = session.History()
	must(t, err)
	measure("loaded")
	must(t, os.Remove(file))
	_, err = session.History()
	must(t, err)
	measure("removed")
	encoded, err := json.Marshal(samples, json.Deterministic(true))
	must(t, err)
	must(t, os.WriteFile(filepath.Join(directory, "images.json"), encoded, 0o600))
	runtime.KeepAlive(session)
}
