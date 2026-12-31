package models

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/v2"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

type streamCase struct {
	Fn       string            `json:"fn"`
	Kind     string            `json:"kind"`
	Model    string            `json:"model"`
	Path     string            `json:"path"`
	Status   int               `json:"status"`
	Response string            `json:"response"`
	Headers  map[string]string `json:"headers"`
	Token    string            `json:"token"`
	Account  *string           `json:"account"`
	Org      *string           `json:"org"`
	Effort   *ReasoningEffort  `json:"effort"`
	Replay   bool              `json:"replay"`
	Pi       bool              `json:"pi"`
	Request  Request           `json:"request"`
}

// serve answers one connection with raw bytes and records what it received.
func serve(t testing.TB, status int, headers map[string]string, response string) (string, chan []any) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	sent := make(chan []any, 1)
	go func() {
		defer func() {
			if err := listener.Close(); err != nil {
				t.Error(err)
			}
		}()
		conn, err := listener.Accept()
		if err != nil {
			sent <- nil
			return
		}
		defer func() {
			if err := conn.Close(); err != nil {
				t.Error(err)
			}
		}()
		request, err := http.ReadRequest(bufio.NewReader(conn))
		if err != nil {
			sent <- nil
			return
		}
		body, _ := io.ReadAll(request.Body)
		received := map[string]string{}
		for name := range request.Header {
			if name != "Content-Length" {
				received[strings.ToLower(name)] = request.Header.Get(name)
			}
		}
		head := fmt.Sprintf("HTTP/1.1 %d X\r\nconnection: close\r\ndate: d\r\ncontent-length: %d\r\n", status, len(response))
		for name, value := range headers {
			head += name + ": " + value + "\r\n"
		}
		sent <- []any{request.Method + " " + request.RequestURI + " " + request.Proto, received, rawJSON(body)}
		if _, err := io.WriteString(conn, head+"\r\n"+response); err != nil {
			t.Error(err)
		}
	}()
	return "http://" + listener.Addr().String(), sent
}

func rawJSON(data []byte) any {
	v, err := parseValue(data)
	if err != nil {
		return nil
	}
	return v.x
}

func eventValue(event Event) []any {
	switch e := event.(type) {
	case ActivityEvent:
		return []any{"activity", e.Activity}
	case RequestSentEvent:
		return []any{"sent"}
	case ResponseHeadersEvent:
		return []any{"headers", e.Status, e.Retries, e.Headers}
	case FirstResponseEvent:
		return []any{"first"}
	case TextDeltaEvent:
		return []any{"text", e.Text}
	case ReasoningDeltaEvent:
		return []any{"reasoning", e.Text}
	case ToolCallReadyEvent:
		return []any{"tool", e.Call}
	}
	return nil
}

func streamResult(t *testing.T, c streamCase) any {
	url, sent := serve(t, c.Status, c.Headers, c.Response)
	kind, ok := ParseKind(c.Kind)
	if !ok {
		t.Fatal(c.Kind)
	}
	account := ""
	if c.Account != nil {
		account = *c.Account
	}
	provider, err := NewHTTPProvider(kind, c.Model, NewSecret(c.Token), url+c.Path, account)
	if err == nil {
		err = provider.SetReasoning(c.Effort)
	}
	if err != nil {
		return map[string]any{"new": err.Error()}
	}
	if c.Org != nil {
		provider.OrgID = *c.Org
	}
	provider.NoReasoningReplay, provider.PiCompatibility = !c.Replay, c.Pi
	events := make(chan Event, 10_000)
	reply, err := provider.Stream(context.Background(), c.Request, events)
	close(events)
	list, reached := []any{}, false
	for event := range events {
		// The recorded Rust events have no early tool name.
		if _, ok := event.(ToolCallNamedEvent); ok {
			continue
		}
		value := eventValue(event)
		reached = reached || value[0] == "headers"
		list = append(list, value)
	}
	var result map[string]any
	if err != nil {
		failure, ok := err.(*Error)
		if !ok {
			t.Fatal(err)
		}
		result = map[string]any{"err": []any{err.Error(), failure.Diagnostic(), failure.CanRetry(), failure.IsRouteUnavailable()}}
	} else {
		result = map[string]any{"ok": reply}
	}
	var request any
	if reached {
		request = <-sent
	}
	return map[string]any{"sent": request, "events": list, "result": result}
}

// The frozen Rust stream fixtures hide provider text. streams_errors.txt holds
// the error text and diagnostic message that each such case shows now.
func providerTexts(t *testing.T) map[int][]any {
	t.Helper()
	data, err := os.ReadFile("testdata/streams_errors.txt")
	if err != nil {
		t.Fatal(err)
	}
	texts := map[int][]any{}
	for line := range strings.Lines(string(data)) {
		number, body, _ := strings.Cut(line, "\t")
		index, err := strconv.Atoi(number)
		if err != nil {
			t.Fatal(err)
		}
		texts[index], _ = rawJSON([]byte(body)).([]any)
	}
	return texts
}

// expectedProviderText changes only the two text fields of a failed result.
func expectedProviderText(expected any, texts []any) {
	if texts == nil {
		return
	}
	failure := expected.(map[string]any)["result"].(map[string]any)["err"].([]any)
	failure[0] = texts[0]
	if texts[1] != nil {
		failure[1].(map[string]any)["message"] = texts[1]
	}
}

// expectedSessionID adds the Command Code header that the Rust client did not
// send. The fixtures name no conversation, so the value is the derived one.
func expectedSessionID(t *testing.T, expected any, c streamCase) {
	t.Helper()
	kind, _ := ParseKind(c.Kind)
	sent, ok := expected.(map[string]any)["sent"].([]any)
	if !ok || !kind.IsCommandCode() {
		return
	}
	provider, err := NewHTTPProvider(kind, c.Model, NewSecret(c.Token), "http://127.0.0.1"+c.Path, "")
	if err != nil {
		t.Fatal(err)
	}
	sent[1].(map[string]any)["commandcode-session-id"] = provider.sessionID(c.Request)
}

func TestStreamsMatchRust(t *testing.T) {
	data, err := os.ReadFile("testdata/streams.txt")
	if err != nil {
		t.Fatal(err)
	}
	lines := bytes.Split(bytes.TrimSuffix(data, []byte("\n")), []byte("\n"))
	texts := providerTexts(t)
	failures := 0
	for i := 0; i+1 < len(lines) && failures < 8; i += 2 {
		var c streamCase
		if err := json.Unmarshal(lines[i], &c); err != nil {
			t.Fatal(err)
		}
		got, err := protocol.Encode(streamResult(t, c))
		if err != nil {
			t.Fatal(err)
		}
		// Preserve the frozen transcript and account for the added host labels.
		for _, message := range c.Request.Messages {
			for _, image := range message.Images {
				if image.Source != nil {
					t.Fatal("stream fixture adapter requires unlabeled images")
				}
			}
		}
		expected := rawJSON(lines[i+1])
		expectedHostImageLabels(expected)
		expectedProviderText(expected, texts[i/2])
		expectedSessionID(t, expected, c)
		want, err := protocol.Encode(expected)
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(got, want) {
			failures++
			at := 0
			for at < len(got) && at < len(want) && got[at] == want[at] {
				at++
			}
			from := max(at-100, 0)
			t.Errorf("case %d %s %s %s\n got %.260s\nwant %.260s", i/2, c.Kind, c.Model, c.Path, got[from:], want[from:])
		}
	}
}
