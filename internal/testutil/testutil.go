// Package testutil reports the failures of test fixture operations.
// Only tests import it.
package testutil

import (
	"errors"
	"io"
	"net"
	"os"
	"syscall"
	"testing"
)

// done reports that the resource was released before this call.
func done(err error) bool {
	return errors.Is(err, os.ErrClosed) || errors.Is(err, net.ErrClosed) ||
		errors.Is(err, os.ErrProcessDone) || errors.Is(err, syscall.ESRCH)
}

// Check fails the test for err but does not stop it, so handler goroutines can
// use it. A resource that is closed or ended already is not a failure.
func Check(t testing.TB, err error) {
	t.Helper()
	if err != nil && !done(err) {
		t.Error(err)
	}
}

// Call runs a release function, such as Shutdown or Kill, and checks it.
// Use it with defer, which would run a direct call too early.
func Call(t testing.TB, release func() error) {
	t.Helper()
	Check(t, release())
}

// Close closes c and checks the result.
func Close(t testing.TB, c io.Closer) {
	t.Helper()
	Check(t, c.Close())
}

// Write writes all of data to w and checks the result.
func Write[T ~string | ~[]byte](t testing.TB, w io.Writer, data T) {
	t.Helper()
	_, err := io.WriteString(w, string(data))
	Check(t, err)
}
