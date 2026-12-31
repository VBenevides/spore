package computeruse

import (
	"io"
	"testing"
)

func closeTestResource(t testing.TB, resource io.Closer) {
	t.Helper()
	if err := resource.Close(); err != nil {
		t.Error(err)
	}
}
