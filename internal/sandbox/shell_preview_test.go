package sandbox

import (
	"bytes"
	"errors"
	"io"
	"os"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestForegroundCaptureCases(t *testing.T) {
	const limit = 50 * 1024
	cases := []struct {
		name, text string
		truncated  bool
	}{
		{"E1_empty", "", false},
		{"E1_single", "one line\n", false},
		{"E2_below", strings.Repeat("x", limit-1), false},
		{"E2_at", strings.Repeat("x", limit), false},
		{"E2_above", strings.Repeat("x", limit+1), true},
		{"E3_diagnostics", "FIRST-ERROR\n" + strings.Repeat("ordinary line\n", 12000) + "FINAL-TRACEBACK\n", true},
		{"E4_oversized_line", "FIRST-ERROR" + strings.Repeat("x", 200000) + "FINAL-TRACEBACK", true},
		{"E4_unicode", "FIRST-ERROR\n" + strings.Repeat("界🦀\n", 12000) + "FINAL-TRACEBACK\n", true},
		{"E4_terminal", "\x1b[31mfirst\x1b[0m\rFIRST-ERROR\n" + strings.Repeat("ordinary\n", 12000) + "\x1b[32mFINAL-TRACEBACK\x1b[0m\n", true},
		{"E8_line_bound", "FIRST-ERROR\n" + strings.Repeat("x\n", 3000) + "FINAL-TRACEBACK\n", true},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			log, err := os.CreateTemp(t.TempDir(), "raw")
			if err != nil {
				t.Fatal(err)
			}
			defer testutil.Close(t, log)
			stopped := false
			got := capture(&smallChunkReader{data: []byte(c.text)}, log, func() { stopped = true }, limit, captureMode{headTail: true, shellOutput: true})
			if got.err != nil || stopped || got.truncated != c.truncated || len(got.text) > limit || !utf8.ValidString(got.text) || strings.ContainsAny(got.text, "\r\x1b") {
				t.Fatalf("capture: bytes=%d truncated=%v stopped=%v err=%v", len(got.text), got.truncated, stopped, got.err)
			}
			if !c.truncated && got.text != c.text {
				t.Fatal("complete output changed")
			}
			if strings.Contains(c.text, "FIRST-ERROR") && (!strings.Contains(got.text, "FIRST-ERROR") || !strings.Contains(got.text, "FINAL-TRACEBACK")) {
				t.Fatal("lost endpoint diagnostic")
			}
			if strings.Count(got.text, "\n") > 2000 {
				t.Fatal("line limit exceeded")
			}
			raw, err := os.ReadFile(log.Name())
			if err != nil || string(raw) != c.text {
				t.Fatal("raw stream changed", err)
			}
		})
	}
}

type smallChunkReader struct{ data []byte }

func (r *smallChunkReader) Read(p []byte) (int, error) {
	if len(r.data) == 0 {
		return 0, io.EOF
	}
	n := copy(p, r.data[:min(7, len(r.data))])
	r.data = r.data[n:]
	return n, nil
}

type brokenCaptureReader struct{}

func (brokenCaptureReader) Read(p []byte) (int, error) {
	return copy(p, "partial"), errors.New("fixture read failed")
}

func TestForegroundCaptureFailures(t *testing.T) {
	t.Run("E6_reader_failure", func(t *testing.T) {
		log, err := os.CreateTemp(t.TempDir(), "raw")
		if err != nil {
			t.Fatal(err)
		}
		defer testutil.Close(t, log)
		got := capture(brokenCaptureReader{}, log, func() {}, 51200, captureMode{shellOutput: true})
		if got.err == nil || !strings.Contains(got.err.Error(), "fixture read failed") {
			t.Fatal(got)
		}
		raw, _ := os.ReadFile(log.Name())
		if string(raw) != "partial" {
			t.Fatal(string(raw))
		}
	})
	t.Run("E6_disk_failure", func(t *testing.T) {
		log, err := os.OpenFile("/dev/full", os.O_WRONLY, 0)
		if err != nil {
			t.Fatal(err)
		}
		defer testutil.Close(t, log)
		stopped := false
		got := capture(bytes.NewBufferString("partial"), log, func() { stopped = true }, 51200, captureMode{shellOutput: true})
		if got.err == nil || !stopped {
			t.Fatal(got, stopped)
		}
	})
}

func TestForegroundPreviewMemoryBound(t *testing.T) {
	p := newShellPreview(51200)
	chunk := []byte(strings.Repeat("x\n", 4096))
	for range 1200 {
		p.push(chunk)
	}
	if len(p.head)+len(p.tail) > 51200 {
		t.Fatal("unbounded capture buffers")
	}
	text, truncated := p.finish(1200 * len(chunk))
	if !truncated || len(text) > 51200 {
		t.Fatal(len(text), truncated)
	}
}
