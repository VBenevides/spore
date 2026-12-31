package sandbox

import (
	"strings"
	"testing"
)

func TestUnsupportedNoexecMountFailsClosed(t *testing.T) {
	folder := t.TempDir()
	_, err := downloadNoexec(folder, false, false)
	if err == nil || !strings.Contains(err.Error(), "noexec mount") || !strings.Contains(err.Error(), "does not allow one") {
		t.Fatal(err)
	}
	for _, test := range []struct {
		folder             string
		supported, already bool
		want               string
	}{{folder, true, false, folder}, {folder, false, true, ""}, {"", false, false, ""}} {
		if got, err := downloadNoexec(test.folder, test.supported, test.already); err != nil || got != test.want {
			t.Fatal(test, got, err)
		}
	}
}
