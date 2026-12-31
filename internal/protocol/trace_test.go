package protocol

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"
)

func traceTo(t testing.TB, path string) {
	t.Helper()
	previousPath, previousOutput := tracePath, traceOutput
	tracePath = path
	traceOutput = sync.OnceValue(func() *os.File {
		file, err := os.OpenFile(path, os.O_WRONLY|os.O_APPEND|os.O_CREATE, 0o600)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() {
			if err := file.Close(); err != nil {
				t.Error(err)
			}
		})
		return file
	})
	t.Cleanup(func() { tracePath, traceOutput = previousPath, previousOutput })
}

func TestTraceIsFreeWhenOff(t *testing.T) {
	previous := tracePath
	tracePath = ""
	t.Cleanup(func() { tracePath = previous })
	allocations := testing.AllocsPerRun(1000, func() {
		Trace(TraceRequestBuild)()
		TraceSince(TraceFrameWait, time.Time{})
		TraceMark(TracePromptSent)
		TraceExit(true)
	})
	if allocations != 0 || Tracing() {
		t.Fatal("tracing costs allocations while off:", allocations)
	}
}

func BenchmarkTraceOff(b *testing.B) {
	previous := tracePath
	tracePath = ""
	b.Cleanup(func() { tracePath = previous })
	for b.Loop() {
		Trace(TraceRequestBuild)()
	}
}

// A record holds only fixed names and numbers, so a trace cannot carry a prompt
// or a credential.
func TestTraceRecordsHoldNoContent(t *testing.T) {
	path := filepath.Join(t.TempDir(), "trace.jsonl")
	traceTo(t, path)
	for stage := range traceNames {
		Trace(TraceStage(stage))()
	}
	TraceMark(TraceStage(len(traceNames))) // an unknown stage writes nothing
	TraceExit(false)
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	lines := strings.Split(strings.TrimSpace(string(data)), "\n")
	if len(lines) != len(traceNames)+1 {
		t.Fatal(len(lines), string(data))
	}
	span := regexp.MustCompile(`^\{"pid":\d+,"stage":"[a-z_]+","start":\d+,"end":\d+\}$`)
	exit := regexp.MustCompile(`^\{"pid":\d+,"process":"client","cpu_ns":\d+\}$`)
	var names []string
	for _, line := range lines[:len(traceNames)] {
		var record struct {
			Stage string `json:"stage"`
		}
		if !span.MatchString(line) || json.Unmarshal([]byte(line), &record) != nil {
			t.Fatal(line)
		}
		names = append(names, record.Stage)
	}
	if !slices.Equal(names, traceNames[:]) || !exit.MatchString(lines[len(traceNames)]) {
		t.Fatal(string(data))
	}
	info, err := os.Stat(path)
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal(info.Mode(), err)
	}
}
