package harness

import (
	"errors"
	"os"
	"path/filepath"
	"syscall"
	"testing"
)

func TestStorageErrorReportIgnoresSuccessAndMissingFiles(t *testing.T) {
	var report StorageReport
	for _, err := range []error{nil, os.ErrNotExist, &os.PathError{Op: "stat", Path: "missing", Err: os.ErrNotExist}} {
		recordStorageError(err, &report)
	}
	if report.Errors != 0 {
		t.Fatal("success or a missing optional path counted as an error", report.Errors)
	}
	recordStorageError(os.ErrPermission, &report)
	recordStorageError(&os.PathError{Op: "close", Path: "directory", Err: syscall.EIO}, &report)
	if report.Errors != 2 {
		t.Fatal("storage failures were not counted", report.Errors)
	}
}

func TestDiscardReplacementClosesAndRemovesOwnedFile(t *testing.T) {
	for _, withPrimary := range []bool{false, true} {
		path := filepath.Join(t.TempDir(), "replacement")
		file, err := os.Create(path)
		must(t, err)
		var primary error
		if withPrimary {
			primary = errors.New("rewrite failed")
		}
		if err := discardReplacement(path, file, primary); err != primary {
			t.Fatalf("discard error = %v, want %v", err, primary)
		}
		if _, err := file.Stat(); !errors.Is(err, os.ErrClosed) {
			t.Fatal("replacement handle was not closed", err)
		}
		if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
			t.Fatal("replacement was not removed", err)
		}
	}
}

func TestDiscardReplacementReportsCleanupFailures(t *testing.T) {
	path := filepath.Join(t.TempDir(), "replacement")
	file, err := os.Create(path)
	must(t, err)
	must(t, file.Close())
	if err := discardReplacement(path, file, nil); !errors.Is(err, os.ErrClosed) {
		t.Fatal("close failure was not reported", err)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("a close failure prevented removal", err)
	}

	for _, withPrimary := range []bool{false, true} {
		directory := t.TempDir()
		file, err := os.Create(filepath.Join(directory, "kept"))
		must(t, err)
		var primary error
		if withPrimary {
			primary = errors.New("rewrite failed")
		}
		err = discardReplacement(directory, file, primary)
		if err == nil || primary != nil && err != primary {
			t.Fatal("removal failure or primary error was lost", err)
		}
		if _, err := file.Stat(); !errors.Is(err, os.ErrClosed) {
			t.Fatal("removal failure prevented close", err)
		}
	}
}

func TestFailedRolloverPoisonsWriterAndKeepsOriginalJournal(t *testing.T) {
	for _, mode := range []string{"owner", "handle"} {
		t.Run(mode, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "journal.jsonl")
			session, err := CreateNewSession(path)
			must(t, err)
			defer checkTestClose(t, session)
			entry := mustJSON(map[string]any{"type": "reasoning", "text": "initial"})
			must(t, session.Append(entry))
			before, err := os.ReadFile(path)
			must(t, err)
			temporary := replaceExtension(path, "jsonl.rollover")
			must(t, os.Mkdir(temporary, 0o700))
			must(t, os.WriteFile(filepath.Join(temporary, "kept"), []byte("obstacle"), 0o600))

			writer := session.shared
			writer.mu.Lock()
			if mode == "owner" {
				err = session.rolloverLocked(writer, 0)
			} else {
				err = writer.rolloverOnDisk(0)
			}
			poisoned := writer.poisoned
			writer.mu.Unlock()
			if err == nil || !poisoned {
				t.Fatal("failed rollover did not stop the writer", err, poisoned)
			}
			if err := session.Append(entry); err == nil {
				t.Fatal("writer accepted an append after failed replacement")
			}
			after, err := os.ReadFile(path)
			must(t, err)
			if string(before) != string(after) {
				t.Fatal("failed replacement changed the original journal")
			}
		})
	}
}

type cleanupTestCloser struct {
	calls int
	err   error
}

func (c *cleanupTestCloser) Close() error {
	c.calls++
	return c.err
}

func TestCloseAfterPreservesOperationErrorAndReportsCloseFailure(t *testing.T) {
	primary := errors.New("operation failed")
	for _, test := range []struct {
		name     string
		primary  error
		closeErr error
		want     error
	}{
		{name: "success"},
		{name: "operation", primary: primary, want: primary},
		{name: "close", closeErr: syscall.EIO, want: syscall.EIO},
		{name: "both", primary: primary, closeErr: syscall.EIO, want: primary},
	} {
		t.Run(test.name, func(t *testing.T) {
			resource := &cleanupTestCloser{err: test.closeErr}
			got := closeAfter(resource, test.primary)
			if resource.calls != 1 || !errors.Is(got, test.want) {
				t.Fatalf("calls=%d error=%v, want %v", resource.calls, got, test.want)
			}
			if test.primary != nil && got != test.primary {
				t.Fatal("operation error identity changed")
			}
			if test.primary == nil && test.closeErr != nil && got.Error() != rustIOError(test.closeErr).Error() {
				t.Fatal("close failure did not use the I/O error representation")
			}
		})
	}
}
