package harness

import (
	"io"
	"testing"
)

func checkTestClose(t testing.TB, resource io.Closer) {
	t.Helper()
	if err := resource.Close(); err != nil {
		t.Error(err)
	}
}
