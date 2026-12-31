package server

import (
	"bytes"
	"context"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

type slowOutput struct{ bytes.Buffer }

func (o *slowOutput) Write(data []byte) (int, error) {
	time.Sleep(5 * time.Millisecond)
	return o.Buffer.Write(data)
}

// The reply to shutdown is still queued when the request loop ends.
func TestServeWritesQueuedRepliesBeforeItStops(t *testing.T) {
	var requests strings.Builder
	for _, request := range []protocol.Request{
		{JSONRPC: "2.0", ID: "init", Command: protocol.InitializeCommand{Version: protocol.Version}},
		{JSONRPC: "2.0", ID: "stop", Command: protocol.ShutdownCommand{}},
	} {
		frame, err := protocol.Encode(request)
		if err != nil {
			t.Fatal(err)
		}
		requests.Write(append(frame, '\n'))
	}
	for range 10 {
		config := harness.DefaultConfig()
		config.Workspace = t.TempDir()
		config.StateDir = filepath.Join(t.TempDir(), "state")
		config.Backend = "none"
		app, err := harness.OpenApplication(config, "", nil)
		if err != nil {
			t.Fatal(err)
		}
		var output slowOutput
		if err := NewServer(app).Serve(context.Background(), strings.NewReader(requests.String()), &output); err != nil {
			t.Fatal(err)
		}
		if !strings.Contains(output.String(), `"id":"stop"`) {
			t.Fatalf("no shutdown reply in %q", output.String())
		}
	}
}
