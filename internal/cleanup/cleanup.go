// Package cleanup reports failures that do not change the result of an
// operation, such as a release after the result is already decided. A failure
// can leave files or processes behind, so it goes to standard error.
package cleanup

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net"
	"os"
	"os/exec"
	"syscall"
)

// expected reports that the resource was released before this call, or that a
// stopped process returned its exit status.
func expected(err error) bool {
	var exit *exec.ExitError
	return errors.Is(err, fs.ErrClosed) || errors.Is(err, net.ErrClosed) ||
		errors.Is(err, fs.ErrNotExist) || errors.Is(err, os.ErrProcessDone) ||
		errors.Is(err, syscall.ESRCH) || errors.As(err, &exit)
}

// Report writes an unexpected failure to standard error.
func Report(err error) {
	if err != nil && !expected(err) {
		fmt.Fprintln(os.Stderr, "spore: non-fatal failure:", err)
	}
}

// Call runs a release function and reports a failure. Use it with defer, which
// would run a direct call too early.
func Call(release func() error) { Report(release()) }

// Close closes c and reports a failure.
func Close(c io.Closer) { Report(c.Close()) }

// Remove removes path and reports a failure. A missing path is not one.
func Remove(path string) { Report(os.Remove(path)) }

// RemoveAll removes path and its contents and reports a failure.
func RemoveAll(path string) { Report(os.RemoveAll(path)) }
