//go:build manual

// A manual JSON-RPC soak at 1, 10, and 100 requests. Run it with:
// go test -tags manual -run Soak -v ./cmd/spore-server
package main

import (
	"fmt"
	"os"
	"slices"
	"strings"
	"testing"
	"time"
)

func descriptors(t *testing.T, pid int) int {
	t.Helper()
	entries, err := os.ReadDir(fmt.Sprintf("/proc/%d/fd", pid))
	if err != nil {
		t.Fatal(err)
	}
	return len(entries)
}

func peakMemory(pid int) string {
	status, _ := os.ReadFile(fmt.Sprintf("/proc/%d/status", pid))
	for line := range strings.Lines(string(status)) {
		if value, found := strings.CutPrefix(line, "VmHWM:"); found {
			return strings.TrimSpace(value)
		}
	}
	return "unknown"
}

func TestRPCSoak(t *testing.T) {
	for _, count := range []int{1, 10, 100} {
		c := newCLI(t)
		s := c.serve("done")
		baseline := descriptors(t, s.pid)
		samples := make([]time.Duration, count)
		for i := range samples {
			id := fmt.Sprint("state", i)
			started := time.Now()
			s.send(id, "state", "")
			if reply := s.response(id); reply["result"] == nil {
				t.Fatal(reply)
			}
			samples[i] = time.Since(started)
		}
		open := descriptors(t, s.pid)
		slices.Sort(samples)
		t.Logf("rpc_soak count=%d p95=%s rss=%s fds=%d", count,
			samples[(count*95+99)/100-1], peakMemory(s.pid), open)
		if open > baseline+8 {
			t.Fatal("descriptor growth", baseline, open)
		}
		s.stop()
	}
}
