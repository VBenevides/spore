package tui

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"io"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

type plainSender struct {
	commands []protocol.Command
	sendErr  error
}

func (s *plainSender) Send(c protocol.Command) (string, error) {
	s.commands = append(s.commands, c)
	return fmt.Sprint(len(s.commands)), s.sendErr
}
func (s *plainSender) FlushPending() error { return nil }
func plainFrame(t *testing.T, v any) ServerMessage {
	t.Helper()
	b, e := protocol.Encode(v)
	if e != nil {
		t.Fatal(e)
	}
	return ServerMessage{Frame: b}
}
func plainEvent(t *testing.T, n uint64, kind protocol.EventKind) ServerMessage {
	t.Helper()
	b, e := protocol.Notification(protocol.Event{Sequence: n, Kind: kind})
	if e != nil {
		t.Fatal(e)
	}
	return ServerMessage{Frame: b}
}
func plainInit(t *testing.T, version any) ServerMessage {
	return plainFrame(t, map[string]any{"jsonrpc": "2.0", "id": "1", "result": map[string]any{"version": version, "state": map[string]any{"session": "fixture"}, "capabilities": []string{"prompt"}}})
}
func TestPlainPromptBoundaries(t *testing.T) {
	for _, v := range []struct {
		s  string
		ok bool
	}{{"", false}, {" \n\t", false}, {"hello\n", true}, {string([]byte{255}), false}, {strings.Repeat("x", 262144), true}, {strings.Repeat("é", 131073), false}} {
		s, e := ReadPlainPrompt(strings.NewReader(v.s))
		if (e == nil) != v.ok || v.ok && s != v.s {
			t.Fatal(len(v.s), e)
		}
	}
}
func TestPlainNegotiatesAndSubmitsOnce(t *testing.T) {
	events := make(chan ServerMessage, 8)
	events <- ServerMessage{Diagnostic: "\x1b[31mstartup\n"}
	events <- plainInit(t, 1)
	events <- plainInit(t, 1)
	events <- plainEvent(t, 1, protocol.TurnStartedEvent{})
	events <- plainEvent(t, 2, protocol.ReasoningDeltaEvent{Text: "PRIVATE_THINKING"})
	events <- plainEvent(t, 3, protocol.TextDeltaEvent{Text: "draft"})
	events <- plainEvent(t, 4, protocol.TurnFinishedEvent{Text: "done\x1b[2J", Status: "completed"})
	close(events)
	sender := new(plainSender)
	var out, diag bytes.Buffer
	if e := RunPlain(context.Background(), sender, events, strings.NewReader("prompt\n"), &out, &diag); e != nil {
		t.Fatal(e)
	}
	if out.String() != "done[2J\n" || diag.String() != "[31mstartup\n" {
		t.Fatal(out.String(), diag.String())
	}
	if len(sender.commands) != 2 {
		t.Fatal(sender.commands)
	}
	if init, ok := sender.commands[0].(protocol.InitializeCommand); !ok || init.Version != 1 {
		t.Fatal(sender.commands[0])
	}
	if prompt, ok := sender.commands[1].(protocol.PromptCommand); !ok || prompt.Text != "prompt\n" || len(prompt.Attachments) != 0 {
		t.Fatal(sender.commands[1])
	}
}
func TestPlainSequenceVersionAndFailure(t *testing.T) {
	cases := []struct {
		name      string
		messages  []ServerMessage
		want, out string
	}{
		{"version", []ServerMessage{plainInit(t, 2)}, "server speaks protocol version 2", ""},
		{"missing-version", []ServerMessage{plainInit(t, nil)}, "server did not report a protocol version", ""},
		{"gap", []ServerMessage{plainInit(t, 1), plainEvent(t, 2, protocol.TurnStartedEvent{})}, "sequence gap", ""},
		{"cancelled", []ServerMessage{plainInit(t, 1), plainEvent(t, 1, protocol.TurnFinishedEvent{Status: "cancelled"})}, "turn cancelled", "\n"},
		{"failed", []ServerMessage{plainInit(t, 1), plainEvent(t, 1, protocol.TurnFinishedEvent{Status: "failed"})}, "turn failed", "Interaction failed without a diagnostic from the server.\n"},
		{"closed", []ServerMessage{{Closed: "server exited"}}, "server exited", ""},
		{"rpc-error", []ServerMessage{plainFrame(t, map[string]any{"error": map[string]string{"message": "refused\a"}})}, "refused", ""},
		{"bad-event", []ServerMessage{{Frame: jsontext.Value(`{"method":"event","params":{}}`)}}, "invalid server event", ""},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			events := make(chan ServerMessage, len(c.messages))
			for _, m := range c.messages {
				events <- m
			}
			close(events)
			var out bytes.Buffer
			e := RunPlain(context.Background(), new(plainSender), events, strings.NewReader("p"), &out, io.Discard)
			if e == nil || !strings.Contains(e.Error(), c.want) || out.String() != c.out {
				t.Fatal(e, out.String())
			}
		})
	}
}
func TestPlainDuplicateEventsAndCancellation(t *testing.T) {
	events := make(chan ServerMessage, 5)
	events <- plainInit(t, 1)
	events <- plainEvent(t, 1, protocol.TurnStartedEvent{})
	events <- plainEvent(t, 1, protocol.TurnStartedEvent{})
	events <- plainEvent(t, 2, protocol.TurnFinishedEvent{Text: "ok", Status: "completed"})
	close(events)
	if e := RunPlain(context.Background(), new(plainSender), events, strings.NewReader("p"), io.Discard, io.Discard); e != nil {
		t.Fatal(e)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	e := RunPlain(ctx, new(plainSender), nil, strings.NewReader("p"), io.Discard, io.Discard)
	if !errors.Is(e, context.Canceled) {
		t.Fatal(e)
	}
}
