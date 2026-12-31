package server

import (
	"bufio"
	"fmt"
	"io"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// selectionServer holds one turn until cancel.
func selectionServer(t *testing.T) (*Server, io.WriteCloser, *bufio.Reader) {
	t.Helper()
	server, input, output, _ := startTestServer(t, `[{"reply":{"text":"held"},"delay_ms":20000},{"reply":{"text":"next"}}]`)
	result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
	result(t, call(t, input, output, "held", protocol.PromptCommand{Text: "hold"}))
	return server, input, output
}

func cancelTurn(t *testing.T, input io.Writer, output *bufio.Reader) {
	t.Helper()
	result(t, call(t, input, output, "cancel", protocol.CancelCommand{}))
	nextEvent(t, output, "turn_finished")
}

func errorText(reply map[string]any) string {
	failure, _ := reply["error"].(map[string]any)
	message, _ := failure["message"].(string)
	return message
}

func TestAccountSelectionWaitsForTheNextPrompt(t *testing.T) {
	server, input, output := selectionServer(t)
	store := harness.CredentialStore(server.app.Config().StateDir)
	var ids []string
	for _, key := range []string{"first-test-key", "second-test-key"} {
		account, err := store.AddAccount("openai-api", models.NewAPIKey(key), nil)
		if err != nil {
			t.Fatal(err)
		}
		ids = append(ids, account.ID)
	}
	if err := store.Select("openai-api", ids[0]); err != nil {
		t.Fatal(err)
	}
	selected := func(want string) {
		t.Helper()
		snapshot, err := store.Snapshot()
		if err != nil || snapshot.SelectedID("openai-api") != want {
			t.Fatal(snapshot.SelectedID("openai-api"), want, err)
		}
	}
	reply := result(t, call(t, input, output, "select", protocol.SelectAccountCommand{Provider: "openai-api", AccountID: ids[1]}))
	if reply["deferred"] != true {
		t.Fatal(reply)
	}
	selected(ids[0])
	cancelTurn(t, input, output)
	selected(ids[0])
	result(t, call(t, input, output, "next", protocol.PromptCommand{Text: "next interaction"}))
	selected(ids[1])
}

func TestFailedSelectionStopsTheNextPrompt(t *testing.T) {
	_, input, output := selectionServer(t)
	invalid := protocol.SelectModelCommand{Provider: "scripted", Model: "invalid"}
	if reply := result(t, call(t, input, output, "select", invalid)); reply["deferred"] != true {
		t.Fatal(reply)
	}
	cancelTurn(t, input, output)
	next := call(t, input, output, "next", protocol.PromptCommand{Text: "next interaction"})
	if !strings.Contains(errorText(next), "pending selection failed") {
		t.Fatal(next)
	}
	state := result(t, call(t, input, output, "after", protocol.StateCommand{}))
	if state["active_turn"] != nil || state["model"] != nil {
		t.Fatal(state["active_turn"], state["model"])
	}
}

func TestSelectionQueueIsBounded(t *testing.T) {
	_, input, output := selectionServer(t)
	invalid := protocol.SelectModelCommand{Provider: "scripted", Model: "invalid"}
	for i := range 32 {
		if reply := result(t, call(t, input, output, fmt.Sprint("select", i), invalid)); reply["deferred"] != true {
			t.Fatal(reply)
		}
	}
	if full := call(t, input, output, "full", invalid); !strings.Contains(errorText(full), "queue is full") {
		t.Fatal(full)
	}
	cancelTurn(t, input, output)
}
