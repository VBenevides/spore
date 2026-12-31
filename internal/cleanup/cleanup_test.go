package cleanup

import (
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// reported returns what run writes to standard error.
func reported(t *testing.T, run func()) string {
	t.Helper()
	read, write, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, read)
	previous := os.Stderr
	os.Stderr = write
	defer func() { os.Stderr = previous }()
	run()
	testutil.Close(t, write)
	data, err := io.ReadAll(read)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func TestReportOnlyUnexpectedFailures(t *testing.T) {
	for _, err := range []error{nil, os.ErrClosed, os.ErrNotExist, os.ErrProcessDone, syscall.ESRCH, &exec.ExitError{}} {
		if out := reported(t, func() { Report(err) }); out != "" {
			t.Errorf("%v was reported: %q", err, out)
		}
	}
	out := reported(t, func() { Report(errors.New("device busy")) })
	if !strings.Contains(out, "non-fatal failure: device busy") {
		t.Fatalf("report = %q", out)
	}
}

func TestCloseAndRemoveAll(t *testing.T) {
	root := t.TempDir()
	file, err := os.Create(filepath.Join(root, "file"))
	if err != nil {
		t.Fatal(err)
	}
	out := reported(t, func() {
		Close(file)
		Close(file)
		Remove(file.Name())
		Remove(file.Name())
		RemoveAll(root)
		RemoveAll(root)
	})
	if out != "" {
		t.Fatalf("report = %q", out)
	}
	if _, err := os.Stat(root); !os.IsNotExist(err) {
		t.Fatal("directory remained")
	}
}
