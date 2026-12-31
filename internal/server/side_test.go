package server

import (
	"bufio"
	"io"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

func sideServer(t *testing.T, script string) (*Server, io.WriteCloser, *bufio.Reader) {
	t.Helper()
	server, input, output, _ := startTestServer(t, script)
	config := server.app.Config()
	server.SetSide(func(resume *string) (Application, error) { return openTestApplication(config, resume) })
	call(t, input, output, "init", protocol.InitializeCommand{Version: 1})
	return server, input, output
}

// finishedTurn reads until the turn ends and returns its status and text.
func finishedTurn(t *testing.T, output *bufio.Reader) (string, string) {
	t.Helper()
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params != nil && params["event"] == "turn_finished" {
			data := params["data"].(map[string]any)
			return data["status"].(string), data["text"].(string)
		}
	}
}

func TestServerRequest(t *testing.T) {
	_, input, output := sideServer(t, `[{"reply":{"text":"# Dark mode\n\nBody"}}]`)
	if got := result(t, call(t, input, output, "1", protocol.RequestCommand{Text: "add dark mode"})); got["detached"] != true {
		t.Fatal(got)
	}
	status, text := finishedTurn(t, output)
	path, saved := strings.CutPrefix(text, "Request saved to ")
	if status != "completed" || !saved || !strings.HasSuffix(path, "_FEAT_dark-mode.md") {
		t.Fatal(status, text)
	}
	if data, err := os.ReadFile(path); err != nil || !strings.HasPrefix(string(data), "> Spore version: ") {
		t.Fatal(string(data), err)
	}
}

func TestServerBtw(t *testing.T) {
	server, input, output := sideServer(t, `[{"reply":{"text":"aside"}},{"reply":{"text":"again"}}]`)
	main := server.app.SessionID()
	first := result(t, call(t, input, output, "1", protocol.BtwCommand{Text: "why?"}))
	session, _ := first["session"].(string)
	if session == "" || session == main || first["detached"] != true {
		t.Fatal(first)
	}
	if status, text := finishedTurn(t, output); status != "completed" || text != "aside" {
		t.Fatal(status, text)
	}
	if got := call(t, input, output, "2", protocol.BtwCommand{Text: "more", Session: &main}); got["error"] == nil {
		t.Fatal(got)
	}
	if got := result(t, call(t, input, output, "3", protocol.BtwCommand{Text: "more", Session: &session})); got["session"] != session {
		t.Fatal(got)
	}
	if status, text := finishedTurn(t, output); status != "completed" || text != "again" {
		t.Fatal(status, text)
	}
	side, err := harness.ReadLiveRecords(server.app.Config().StateDir, session)
	if err != nil || strings.Count(joined(side), `"btw_message"`) != 2 {
		t.Fatal(joined(side), err)
	}
	records, err := harness.ReadLiveRecords(server.app.Config().StateDir, main)
	if err != nil || strings.Contains(joined(records), "btw_") {
		t.Fatal(joined(records), err)
	}
}

func joined[T ~[]byte](records []T) string {
	var out strings.Builder
	for _, record := range records {
		out.Write(record)
		out.WriteByte('\n')
	}
	return out.String()
}
