package documents

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestRenderPaginationContract(t *testing.T) {
	var lines Lines
	for _, entry := range []struct{ section, text string }{{"--- Page 1 ---", "a\nb"}, {"--- Page 2 ---", "c"}} {
		if err := lines.section(entry.section); err != nil {
			t.Fatal(err)
		}
		if err := lines.push("", entry.text); err != nil {
			t.Fatal(err)
		}
	}
	first, err := render(PDF, []byte("bytes"), &lines, 3, 1)
	if err != nil || !strings.Contains(first.Stdout, "--- Page 1 ---\nb\nNext-Offset: 4") || strings.Contains(first.Stdout, "3: ") || !first.Truncated {
		t.Fatal(first, err)
	}
	again, err := render(PDF, []byte("bytes"), &lines, 3, 1)
	if err != nil || again != first {
		t.Error(again, err)
	}
	changed, err := render(PDF, []byte("changed"), &lines, 3, 1)
	if err != nil || changed.Stdout == first.Stdout {
		t.Error(changed, err)
	}
	second, err := render(PDF, []byte("bytes"), &lines, 4, 2)
	if err != nil || strings.Contains(second.Stdout, "Page 1") || !strings.Contains(second.Stdout, "--- Page 2 ---\nc") {
		t.Error(second, err)
	}
	tail, err := render(PDF, []byte("bytes"), &lines, 6, 200)
	if err != nil || !strings.Contains(tail.Stdout, "Extracted-Range: empty") || tail.Truncated {
		t.Error(tail, err)
	}
	for _, window := range [][2]int{{0, 1}, {1, 0}, {1, 2001}} {
		if _, err := render(PDF, nil, &lines, window[0], window[1]); !errors.Is(err, ErrInvalidRange) {
			t.Error(window, err)
		}
	}
	if _, err := render(PDF, nil, &lines, 1, 2000); err != nil {
		t.Error(err)
	}
}

func TestLongUnicodeDocumentContinuations(t *testing.T) {
	var lines Lines
	if err := lines.section("--- Page 3 ---"); err != nil {
		t.Fatal(err)
	}
	original := strings.Repeat("é🙂", 30000)
	if err := lines.push("", original); err != nil {
		t.Fatal(err)
	}
	var rebuilt strings.Builder
	for offset := 1; ; {
		output, err := render(PDF, nil, &lines, offset, 2000)
		if err != nil || len(output.Stdout) > 50*1024 || !strings.Contains(output.Stdout, "--- Page 3 ---") {
			t.Fatal(len(output.Stdout), err)
		}
		next := 0
		for _, line := range strings.Split(output.Stdout, "\n") {
			if strings.HasPrefix(line, "é") || strings.HasPrefix(line, "🙂") {
				rebuilt.WriteString(line)
			}
			if value, ok := strings.CutPrefix(line, "Next-Offset: "); ok {
				next, err = strconv.Atoi(value)
				if err != nil {
					t.Fatal(err)
				}
			}
		}
		if !output.Truncated {
			break
		}
		if next <= offset {
			t.Fatal("continuation did not advance")
		}
		offset = next
	}
	if rebuilt.String() != original {
		t.Error("continuations changed text")
	}
}

func TestRealWorkerContainsInvalidDocuments(t *testing.T) {
	for _, data := range [][]byte{[]byte("PK\x03\x04private secret"), []byte("\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1password"), []byte("not a document")} {
		_, err := Run(context.Background(), command("ok"), Request{Data: data, Path: "private.docx", Offset: 1, Limit: 200})
		if !errors.Is(err, ErrInvalidPackage) {
			t.Fatal(err)
		}
		for _, secret := range []string{"secret", "password", "private.docx"} {
			if strings.Contains(err.Error(), secret) {
				t.Error("worker error leaked input")
			}
		}
	}
	if memoryBytes != 1024*1024*1024 || WorkerSeconds != 30 {
		t.Error("worker limits changed")
	}
}

func TestCacheSecondPageAndLRU(t *testing.T) {
	directory := t.TempDir()
	data := docxFixture(t)
	read := func(mode string, source []byte, offset int, budget int64) error {
		_, err := runCached(context.Background(), command(mode), Request{Data: source, Path: "file.docx", Offset: offset, Limit: 1}, directory, budget)
		return err
	}
	if err := read("ok", data, 1, maxCacheBytes); err != nil {
		t.Fatal(err)
	}
	if err := read("exit", data, 2, maxCacheBytes); err != nil {
		t.Fatal("second page started a worker", err)
	}
	entries, err := os.ReadDir(directory)
	if err != nil || len(entries) != 1 {
		t.Fatal(entries, err)
	}
	info, err := entries[0].Info()
	if err != nil {
		t.Fatal(err)
	}
	budget := info.Size() * 2
	b, c := append(append([]byte(nil), data...), 0), append(append([]byte(nil), data...), 1)
	if err := read("exit", b, 2, maxCacheBytes); err != ErrWorkerFailed {
		t.Fatal("changed input used cached extraction", err)
	}
	for _, source := range [][]byte{b, data, c} {
		time.Sleep(20 * time.Millisecond)
		if err := read("ok", source, 1, budget); err != nil {
			t.Fatal(err)
		}
	}
	entries, err = os.ReadDir(directory)
	if err != nil || len(entries) != 2 {
		t.Fatal(entries, err)
	}
	for _, source := range [][]byte{data, c} {
		if err := read("exit", source, 1, budget); err != nil {
			t.Error("recent entry was evicted", err)
		}
	}
	if err := read("exit", b, 1, budget); err != ErrWorkerFailed {
		t.Error("old entry remained", err)
	}
}

func TestRepeatedWorkerFailuresReleaseDescriptors(t *testing.T) {
	if _, err := os.Stat("/proc/self/fd"); err != nil {
		t.Skip("descriptor probe needs Linux procfs")
	}
	if os.Getenv("SPORE_GO_DOCUMENT_FD_PROBE") == "" {
		child := exec.Command(os.Args[0], "-test.run=^TestRepeatedWorkerFailuresReleaseDescriptors$")
		child.Env = append(os.Environ(), "SPORE_GO_DOCUMENT_FD_PROBE=1")
		if output, err := child.CombinedOutput(); err != nil {
			t.Fatalf("descriptor probe: %s: %v", output, err)
		}
		return
	}
	count := func() int {
		paths, err := filepath.Glob("/proc/self/fd/*")
		if err != nil {
			t.Fatal(err)
		}
		return len(paths)
	}
	request := Request{Path: "x.pdf", Offset: 1, Limit: 200}
	// Prime the runtime poller before the isolated descriptor count.
	if _, err := Run(context.Background(), command("exit"), request); err != ErrWorkerFailed {
		t.Fatal(err)
	}
	before := count()
	for range 25 {
		if _, err := Run(context.Background(), command("exit"), request); err != ErrWorkerFailed {
			t.Fatal(err)
		}
	}
	if after := count(); after > before+2 {
		t.Errorf("descriptors grew from %d to %d", before, after)
	}
}
