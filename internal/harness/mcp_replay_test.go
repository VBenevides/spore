package harness

import (
	"context"
	"encoding/json/v2"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestMcpHTTPDoesNotReplayToolCallAfterLostResponse(t *testing.T) {
	var calls atomic.Int32
	var keys atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, present := r.Header["Idempotency-Key"]; present {
			keys.Add(1)
		}
		var message struct {
			ID     uint64 `json:"id"`
			Method string `json:"method"`
		}
		if err := json.UnmarshalRead(r.Body, &message); err != nil {
			t.Error(err)
			w.WriteHeader(400)
			return
		}
		if message.Method == "tools/call" {
			calls.Add(1)
			connection, _, err := w.(http.Hijacker).Hijack()
			if err != nil {
				t.Error(err)
				return
			}
			testutil.Close(t, connection)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		testutil.Write(t, w, fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"result":{}}`, message.ID))
	}))
	defer server.Close()
	target, err := url.Parse(server.URL)
	must(t, err)
	session := mcpHTTPSession{endpoint: target, admission: mcpHTTPLoopback, limits: mcpHTTPLimitsFor("call")}
	defer session.connection.close()
	// Prime a reusable connection. A replayable POST on that connection would
	// be retried if its response is lost after the server executes the request.
	_, err = session.request(context.Background(), 7, "tools/list", map[string]any{})
	must(t, err)
	_, err = session.request(context.Background(), 8, "tools/call", map[string]any{"name": "mutation"})
	if err == nil {
		t.Fatal("lost response reported success")
	}
	if calls.Load() != 1 {
		t.Fatal("tool call replayed", calls.Load())
	}
	if keys.Load() != 0 {
		t.Fatal("internal retry marker sent to server")
	}
}
