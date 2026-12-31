package models

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"reflect"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func testProvider(t *testing.T, url string) *HTTPProvider {
	t.Helper()
	p, err := NewHTTPProvider(OpenAI, "fixture", NewSecret("fixture"), url+"/v1/chat/completions", "")
	if err != nil {
		t.Fatal(err)
	}
	return p
}

func ask() Request { return Request{Messages: []Message{UserMessage("work")}, MaxOutputTokens: 10} }

// pieces returns at most size bytes for each read.
type pieces struct {
	data []byte
	size int
}

func (p *pieces) Read(out []byte) (int, error) {
	if len(p.data) == 0 {
		return 0, io.EOF
	}
	n := copy(out[:min(len(out), p.size)], p.data)
	p.data = p.data[n:]
	return n, nil
}

// E1: every recorded stream gives one result for all chunk sizes.
func TestChunkSizesKeepTheResult(t *testing.T) {
	data, err := os.ReadFile("testdata/streams.txt")
	if err != nil {
		t.Fatal(err)
	}
	lines := bytes.Split(data, []byte("\n"))
	seen := map[string]bool{}
	for i := 0; i+1 < len(lines); i += 2 {
		var c streamCase
		if err := json.Unmarshal(lines[i], &c); err != nil {
			t.Fatal(err)
		}
		if c.Status != 200 || seen[c.Kind+c.Path+c.Response] {
			continue
		}
		seen[c.Kind+c.Path+c.Response] = true
		kind, _ := ParseKind(c.Kind)
		p, err := NewHTTPProvider(kind, c.Model, NewSecret("t"), "http://127.0.0.1:1"+c.Path, "a")
		if err != nil {
			continue
		}
		run := func(size int) string {
			x := p.newExchange(context.Background())
			defer x.cancel(nil)
			events := make(chan Event, 100_000)
			body := &pieces{[]byte(c.Response), size}
			var reply Reply
			var err error
			if p.usesGenerate() {
				reply, err = p.readCommandCode(x, body, events)
			} else {
				reply, err = p.readEvents(x, body, c.Request, events)
			}
			close(events)
			list := []any{}
			for event := range events {
				list = append(list, eventValue(event))
			}
			failure := ""
			if err != nil {
				failure = err.Error()
			}
			out, encodeErr := protocol.Encode([]any{reply, list, failure})
			if encodeErr != nil {
				t.Fatal(encodeErr)
			}
			return string(out)
		}
		whole := run(1 << 20)
		for _, size := range []int{1, 2, 3, 7, 64} {
			if got := run(size); got != whole {
				t.Errorf("%s %s size %d\n got %.300s\nwant %.300s", c.Kind, c.Path, size, got, whole)
			}
		}
	}
	if len(seen) < 40 {
		t.Fatal("too few streams", len(seen))
	}
}

func TestDecoder(t *testing.T) {
	input := "data: é界🦀\r\ndata: second\r\n\r\n: comment\ndata: next\n\ndata: [DONE]\n\n"
	for _, size := range []int{1, 2, 3, 16, 1024} {
		var d decoder
		var events []string
		for chunk := []byte(input); len(chunk) > 0; chunk = chunk[min(size, len(chunk)):] {
			list, err := d.push(chunk[:min(size, len(chunk))])
			if err != nil {
				t.Fatal(err)
			}
			events = append(events, list...)
		}
		if !reflect.DeepEqual(events, []string{"é界🦀\nsecond", "next", "[DONE]"}) {
			t.Fatal(size, events)
		}
	}
	bad := func(d *decoder, chunk string) bool {
		_, err := d.push([]byte(chunk))
		return err != nil
	}
	if !bad(&decoder{}, "data: \xff\n\n") {
		t.Error("invalid UTF-8 passed")
	}
	d := &decoder{}
	if bad(d, strings.Repeat("x", maxEventBytes)) || !bad(d, "x") {
		t.Error("unfinished line limit")
	}
	d = &decoder{}
	line := "data: " + strings.Repeat("x", 600_000) + "\n"
	if bad(d, line) || !bad(d, line) {
		t.Error("event limit")
	}
	if got := truncateUTF8("aé界", 3); got != "aé" {
		t.Error(got)
	}
}

func TestStreamSizeLimit(t *testing.T) {
	p := testProvider(t, "http://127.0.0.1:1")
	x := p.newExchange(context.Background())
	defer x.cancel(nil)
	body := strings.NewReader(strings.Repeat(": x\n\n", maxStreamBytes/5+10))
	_, err := p.readEvents(x, body, ask(), make(chan Event, 1))
	if err == nil || !strings.Contains(err.Error(), "16 MiB") {
		t.Fatal(err)
	}
}

// hanging sends one delta and keeps the body open until the client leaves.
func hanging(t *testing.T, closed chan<- struct{}) *httptest.Server {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, err := io.Copy(io.Discard, r.Body); err != nil {
			t.Error(err)
		}
		if _, err := io.WriteString(w, "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"); err != nil {
			t.Error(err)
		}
		w.(http.Flusher).Flush()
		<-r.Context().Done()
		closed <- struct{}{}
	}))
	t.Cleanup(server.Close)
	return server
}

func waitText(t *testing.T, events <-chan Event) {
	t.Helper()
	for {
		select {
		case event := <-events:
			if delta, ok := event.(TextDeltaEvent); ok && delta.Text == "partial" {
				return
			}
		case <-time.After(5 * time.Second):
			t.Fatal("no partial text")
		}
	}
}

// E2: cancellation closes the request and leaves no goroutine.
func TestCancelClosesTheRequest(t *testing.T) {
	closed := make(chan struct{}, 1)
	server := hanging(t, closed)
	before := runtime.NumGoroutine()
	for _, unread := range []bool{false, true} {
		p := testProvider(t, server.URL)
		events := make(chan Event, 16)
		if unread {
			events = make(chan Event)
		}
		ctx, cancel := context.WithCancel(context.Background())
		result := make(chan error, 1)
		go func() {
			_, err := p.Stream(ctx, ask(), events)
			result <- err
		}()
		if !unread {
			waitText(t, events)
		} else {
			<-events // RequestSent; nothing reads the next event.
			time.Sleep(50 * time.Millisecond)
		}
		cancel()
		select {
		case err := <-result:
			if !errors.Is(err, context.Canceled) {
				t.Fatal(err)
			}
		case <-time.After(5 * time.Second):
			t.Fatal("stream did not stop")
		}
		<-closed
	}
	httpClient().CloseIdleConnections()
	for deadline := time.Now().Add(5 * time.Second); runtime.NumGoroutine() > before; {
		if time.Now().After(deadline) {
			t.Fatalf("goroutines: %d before, %d after", before, runtime.NumGoroutine())
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestIdleTimeout(t *testing.T) {
	closed := make(chan struct{}, 2)
	server := hanging(t, closed)
	p := testProvider(t, server.URL)
	p.idleTimeout = 100 * time.Millisecond
	_, err := p.Stream(context.Background(), ask(), make(chan Event, 16))
	if !errors.Is(err, ErrIdleTimeout) {
		t.Fatal(err)
	}
	<-closed
	silent := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		if _, err := io.Copy(io.Discard, r.Body); err != nil {
			t.Error(err)
		}
		<-r.Context().Done()
	}))
	defer silent.Close()
	p = testProvider(t, silent.URL)
	p.idleTimeout = 100 * time.Millisecond
	if _, err := p.Stream(context.Background(), ask(), make(chan Event, 16)); !errors.Is(err, ErrIdleTimeout) {
		t.Fatal("headers:", err)
	}
}

// E3: each status has a fixed number of attempts.
func TestRetryCounts(t *testing.T) {
	for _, c := range []struct {
		status     int
		retryAfter string
		retries    int
		hits       int32
		want       string
	}{
		{500, "", 2, 1, "HTTP 500"},
		{502, "", 2, 3, "recovery stopped after 3 attempts"},
		{503, "0", 1, 2, "recovery stopped after 2 attempts"},
		{504, "3", 2, 1, "HTTP 504"},
		{503, "soon", 2, 1, "HTTP 503"},
		{503, "", 0, 1, "HTTP 503"},
		{429, "", 2, 1, "quota"},
		{401, "", 2, 1, "HTTP 401"},
		{413, "", 2, 1, "context limit"},
		{302, "", 2, 1, "HTTP 302"},
	} {
		var hits atomic.Int32
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			hits.Add(1)
			if c.retryAfter != "" {
				w.Header().Set("Retry-After", c.retryAfter)
			}
			w.Header().Set("Location", "/elsewhere")
			w.WriteHeader(c.status)
		}))
		p := testProvider(t, server.URL)
		if err := p.SetRetries(c.retries); err != nil {
			t.Fatal(err)
		}
		events := make(chan Event, 32)
		_, err := p.Stream(context.Background(), ask(), events)
		server.Close()
		if err == nil || !strings.Contains(err.Error(), c.want) || hits.Load() != c.hits {
			t.Errorf("status %d: %d hits, %v", c.status, hits.Load(), err)
		}
	}
	p := testProvider(t, "http://127.0.0.1:1")
	if p.SetRetries(3) == nil || p.SetLimits(10, 10) == nil {
		t.Error("invalid settings passed")
	}
}

func TestRefusedConnectionIsRetried(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	address := listener.Addr().String()
	must(t, listener.Close())
	p := testProvider(t, "http://"+address)
	if err := p.SetRetries(2); err != nil {
		t.Fatal(err)
	}
	events := make(chan Event, 32)
	_, err = p.Stream(context.Background(), ask(), events)
	var failure *Error
	if !errors.As(err, &failure) || failure.Kind != RetryExhausted || failure.Attempts != 3 || failure.Source.Kind != Transport {
		t.Fatal(err)
	}
	if !strings.Contains(string(failure.Diagnostic()), `"is_connect":true`) || strings.Contains(string(failure.Diagnostic()), address+"/v1") {
		t.Error(string(failure.Diagnostic()))
	}
}

// E4: a certificate that the system roots do not cover is a transport failure.
func TestUntrustedCertificate(t *testing.T) {
	server := httptest.NewTLSServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {
		t.Error("the request reached an untrusted server")
	}))
	defer server.Close()
	server.Config.ErrorLog = nil
	_, err := testProvider(t, server.URL).Stream(context.Background(), ask(), make(chan Event, 8))
	var failure *Error
	if !errors.As(err, &failure) || failure.Kind != Transport || failure.Message != "connection failed" {
		t.Fatal(err)
	}
}
