package models

import (
	"context"
	"encoding/pem"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"runtime"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// The system root pool is cached, so each probe runs in a fresh process.
func TestSystemRoots(t *testing.T) {
	if url := os.Getenv("SPORE_TEST_TLS_URL"); url != "" {
		_, err := testProvider(t, url).Stream(context.Background(), ask(), make(chan Event, 16))
		if trusted := os.Getenv("SPORE_TEST_TLS_TRUSTED") == "true"; trusted != (err == nil) {
			t.Fatal(trusted, err)
		}
		return
	}
	if runtime.GOOS != "linux" {
		t.Skip("SSL_CERT_FILE selects the roots on Linux")
	}
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		testutil.Write(t, w, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer server.Close()
	root := t.TempDir()
	trusted, empty := root+"/ca.pem", root+"/empty.pem"
	certificate := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: server.Certificate().Raw})
	for path, data := range map[string][]byte{trusted: certificate, empty: nil} {
		if err := os.WriteFile(path, data, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	for file, ok := range map[string]string{trusted: "true", empty: "false"} {
		probe := exec.Command(os.Args[0], "-test.run=^TestSystemRoots$")
		probe.Env = append(os.Environ(), "SPORE_TEST_TLS_URL="+server.URL, "SPORE_TEST_TLS_TRUSTED="+ok,
			"SSL_CERT_FILE="+file, "SSL_CERT_DIR="+root+"/none")
		if output, err := probe.CombinedOutput(); err != nil {
			t.Errorf("trusted=%s: %v\n%s", ok, err, output)
		}
	}
}
