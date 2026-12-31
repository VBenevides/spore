//go:build manual

// A manual API proxy soak at 1, 10, and 100 requests. Run it with:
// go test -tags manual -run Soak -v ./internal/server
package server

import (
	"context"
	"encoding/json/jsontext"
	"io"
	"net/http"
	"os"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestProxySoak(t *testing.T) {
	open := func() int {
		entries, err := os.ReadDir("/proc/self/fd")
		if err != nil {
			t.Fatal(err)
		}
		return len(entries)
	}
	for _, count := range []int{1, 10, 100} {
		key, err := LoadProxyKey(privateRoot(t))
		if err != nil {
			t.Fatal(err)
		}
		listener, err := StartListener(0, key, func(context.Context, string, string, jsontext.Value) *Response {
			return jsonResponse(200, map[string]any{"ok": true})
		}, DefaultLimits())
		if err != nil {
			t.Fatal(err)
		}
		url := "http://127.0.0.1:" + strconv.Itoa(int(listener.Port())) + "/v1/messages"
		baseline := open()
		samples := make([]time.Duration, count)
		for i := range samples {
			request, err := http.NewRequest("POST", url, strings.NewReader(`{"model":"test","messages":[]}`))
			if err != nil {
				t.Fatal(err)
			}
			request.Header.Set("Authorization", "Bearer "+key.value)
			request.Header.Set("Content-Type", "application/json")
			started := time.Now()
			response, err := http.DefaultClient.Do(request)
			if err != nil || response.StatusCode != 200 {
				t.Fatal(response, err)
			}
			_, _ = io.Copy(io.Discard, response.Body)
			response.Body.Close()
			samples[i] = time.Since(started)
		}
		final := open()
		slices.Sort(samples)
		t.Logf("api_proxy_soak count=%d p95=%s fds=%d", count, samples[(count*95+99)/100-1], final)
		if final > baseline+8 {
			t.Fatal("descriptor growth", baseline, final)
		}
		listener.Stop()
	}
}
