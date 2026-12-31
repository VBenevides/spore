package harness

import (
	"bytes"
	"context"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"
)

func TestDownloadReportsItsProgress(t *testing.T) {
	body := bytes.Repeat([]byte("x"), 1<<20)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Length", "1048576")
		_, _ = w.Write(body)
	}))
	defer server.Close()
	var steps []InstallProgress
	ctx := WithInstallProgress(context.Background(), func(step InstallProgress) { steps = append(steps, step) })
	step := installStep{ctx, t.TempDir(), t.TempDir()}
	if _, err := step.download(server.URL, filepath.Join(step.root, "headless-shell.archive"), maxExtensionBytes, false); err != nil {
		t.Fatal(err)
	}
	last := InstallProgress{Stage: "Downloading headless-shell", Done: 1 << 20, Total: 1 << 20}
	if len(steps) < 2 || steps[0] != (InstallProgress{Stage: "Downloading headless-shell"}) || steps[len(steps)-1] != last {
		t.Fatal(steps)
	}
	for i := 1; i < len(steps); i++ {
		if steps[i].Done < steps[i-1].Done {
			t.Fatal("progress went back", steps)
		}
	}
}
