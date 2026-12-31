package harness

import (
	"context"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

// Command Code requires one stable id for each conversation.
func TestCommandCodeSendsOneSessionIDPerConversation(t *testing.T) {
	t.Setenv("COMMAND_CODE_API_KEY", "fixture-key")
	var mu sync.Mutex
	var sent []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		sent = append(sent, r.Header.Get("CommandCode-Session-Id"))
		mu.Unlock()
		w.Header().Set("content-type", "text/event-stream")
		_, _ = w.Write([]byte(`data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}` + "\n\ndata: [DONE]\n\n"))
	}))
	defer server.Close()
	// last returns the header of the newest request, once there are count.
	last := func(count int) string {
		t.Helper()
		for deadline := time.Now().Add(30 * time.Second); ; time.Sleep(10 * time.Millisecond) {
			mu.Lock()
			values := sent
			mu.Unlock()
			if len(values) >= count {
				return values[len(values)-1]
			}
			if time.Now().After(deadline) {
				t.Fatal("requests sent:", len(values))
			}
		}
	}

	config := DefaultConfig()
	config.Workspace, config.StateDir = t.TempDir(), filepath.Join(t.TempDir(), "state")
	config.DelegationEnabled = true
	kind, model := models.CommandCode, "fixture-model"
	endpoint := server.URL + "/v1/chat/completions"
	config.Provider, config.Model, config.Endpoint = &kind, &model, &endpoint
	worker, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	app, err := OpenApplication(config, worker, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, app)
	events := make(chan agent.Event, 256)
	drained := make(chan struct{})
	go func() {
		defer close(drained)
		for range events {
		}
	}()
	defer func() {
		close(events)
		<-drained
	}()

	id := app.SessionID()
	for turn := 1; turn <= 2; turn++ {
		if _, err := app.RunPrompt(context.Background(), "hi", events); err != nil {
			t.Fatal(err)
		}
		if got := last(turn); id == "" || got != id {
			t.Fatalf("turn %d sent %q, want %q", turn, got, id)
		}
	}
	if err := app.RunBtw(context.Background(), "side question", events); err != nil {
		t.Fatal(err)
	}
	if got := last(3); got != id {
		t.Fatalf("side question sent %q", got)
	}
	job, err := app.CompactionJob()
	if err != nil {
		t.Fatal(err)
	}
	job.Run(context.Background(), events)
	if got := last(4); got != id {
		t.Fatalf("compaction sent %q", got)
	}
	mu.Lock()
	before := len(sent)
	mu.Unlock()
	if _, err := app.delegation.Spawn(context.Background(), "child task"); err != nil {
		t.Fatal(err)
	}
	if got := last(before + 1); !strings.HasPrefix(got, id+"-") {
		t.Fatalf("subagent sent %q", got)
	}
}
