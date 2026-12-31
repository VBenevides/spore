package secrets

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"
)

func writeDotenv(t *testing.T, path, text string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
}

func counts(f *Filter) (int, int) {
	f.walk.Lock()
	defer f.walk.Unlock()
	return f.walks, f.reads
}

func TestWaitingCallersShareOneWalk(t *testing.T) {
	root := t.TempDir()
	writeDotenv(t, filepath.Join(root, ".env"), "API_KEY=shared-private-value\n")
	state := filepath.Join(root, "state")
	filter := NewFilter(root, state)
	if NewFilter(root, state) != filter {
		t.Fatal("the workspace has two filters")
	}
	filter.walk.Lock()
	var group sync.WaitGroup
	for range 4 {
		group.Go(func() {
			snapshot, err := filter.Refresh()
			if err != nil || strings.Contains(snapshot.Redact("shared-private-value"), "private") {
				t.Error(err)
			}
		})
	}
	for filter.requests.Load() < 4 {
		runtime.Gosched()
	}
	filter.walk.Unlock()
	group.Wait()
	if walks, _ := counts(filter); walks != 1 {
		t.Fatal(walks)
	}
}

func TestUnchangedFileIsReadOnceAndFailuresRepeat(t *testing.T) {
	root := t.TempDir()
	dotenv := filepath.Join(root, ".env")
	writeDotenv(t, dotenv, "API_KEY=first-private-value\n")
	filter := NewFilter(root, filepath.Join(root, "state"))
	refresh := func() Snapshot {
		t.Helper()
		snapshot, err := filter.Refresh()
		if err != nil {
			t.Fatal(err)
		}
		return snapshot
	}
	refresh()
	time.Sleep(settle + 100*time.Millisecond)
	refresh()
	refresh()
	if walks, reads := counts(filter); walks != 3 || reads != 2 {
		t.Fatal(walks, reads)
	}
	// The same size, a new content and a restored modification time.
	info, err := os.Stat(dotenv)
	if err != nil {
		t.Fatal(err)
	}
	writeDotenv(t, dotenv, "API_KEY=other-private-value\n")
	if err := os.Chtimes(dotenv, info.ModTime(), info.ModTime()); err != nil {
		t.Fatal(err)
	}
	snapshot := refresh()
	for _, value := range []string{"other-private-value", "first-private-value"} {
		if strings.Contains(snapshot.Redact(value), "private") {
			t.Fatal(value)
		}
	}
	writeDotenv(t, filepath.Join(root, ".env.local"), "API_KEY=added-private-value\n")
	if strings.Contains(refresh().Redact("added-private-value"), "private") {
		t.Fatal("new file not seen")
	}

	bad := t.TempDir()
	writeDotenv(t, filepath.Join(bad, ".env"), "API_KEY='unterminated\n")
	filter = NewFilter(bad, filepath.Join(bad, "state"))
	if _, err := filter.Refresh(); err == nil {
		t.Fatal("bad file accepted")
	}
	time.Sleep(settle + 100*time.Millisecond)
	for range 2 {
		if _, err := filter.Refresh(); err == nil {
			t.Fatal("failure was forgotten")
		}
	}
	if walks, reads := counts(filter); walks != 3 || reads != 3 {
		t.Fatal(walks, reads)
	}
}
