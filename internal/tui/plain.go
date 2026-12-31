package tui

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// RequestSender is the nonblocking command boundary shared by the plain and
// interactive clients. It never grants approval on behalf of the operator.
type RequestSender interface {
	Send(protocol.Command) (string, error)
	FlushPending() error
}

func ReadPlainPrompt(input io.Reader) (string, error) {
	b, e := io.ReadAll(io.LimitReader(input, 262145))
	if e != nil {
		return "", e
	}
	if len(b) > 262144 {
		return "", errors.New("prompt exceeds size limit")
	}
	if !utf8.Valid(b) {
		return "", errors.New("prompt is not UTF-8")
	}
	if strings.TrimSpace(string(b)) == "" {
		return "", errors.New("plain mode needs a prompt on stdin")
	}
	return string(b), nil
}

// RunPlain consumes the same typed server events as the interactive client.
// It prints only the final answer (not reasoning, tools, credentials or menus).
// The caller owns Connection.Close so diagnostics can be reported after cleanup.
func RunPlain(ctx context.Context, connection RequestSender, events <-chan ServerMessage, input io.Reader, output, diagnostics io.Writer) error {
	prompt, e := ReadPlainPrompt(input)
	if e != nil {
		return e
	}
	if _, e = connection.Send(protocol.InitializeCommand{Version: protocol.Version}); e != nil {
		return e
	}
	var state ClientProtocol
	submitted := false
	ticker := time.NewTicker(20 * time.Millisecond)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-ticker.C:
			if e := connection.FlushPending(); e != nil {
				return e
			}
		case message, ok := <-events:
			if !ok {
				return errors.New("server disconnected before the final result")
			}
			if message.Closed != "" {
				return errors.New(Sanitize(message.Closed))
			}
			if message.Diagnostic != "" {
				if _, e := fmt.Fprintln(diagnostics, Sanitize(strings.TrimSpace(message.Diagnostic))); e != nil {
					return e
				}
				continue
			}
			if message.Frame == nil {
				continue
			}
			var frame map[string]jsontext.Value
			if json.Unmarshal(message.Frame, &frame) != nil {
				return errors.New("invalid JSON from server")
			}
			if raw, ok := frame["error"]; ok {
				var failure struct {
					Message string `json:"message"`
				}
				_ = json.Unmarshal(raw, &failure)
				if failure.Message == "" {
					failure.Message = "protocol error"
				}
				return errors.New(Sanitize(failure.Message))
			}
			var method string
			_ = json.Unmarshal(frame["method"], &method)
			if method == "event" {
				var event protocol.Event
				if json.Unmarshal(frame["params"], &event) != nil {
					return errors.New("invalid server event")
				}
				applied := protocol.Trace(protocol.TraceProtocol)
				accepted, e := state.AcceptEvent(event)
				applied()
				if e != nil {
					return e
				}
				if !accepted {
					continue
				}
				switch kind := event.Kind.(type) {
				case protocol.TurnFinishedEvent:
					text := kind.Text
					if kind.Status == "failed" && strings.TrimSpace(text) == "" {
						text = "Interaction failed without a diagnostic from the server."
					}
					if _, e := fmt.Fprintln(output, Sanitize(text)); e != nil {
						return e
					}
					protocol.TraceMark(protocol.TraceTurnShown)
					if kind.Status != "completed" {
						return fmt.Errorf("turn %s", Sanitize(kind.Status))
					}
					return nil
				}
			} else if result, ok := frame["result"]; ok {
				if e := state.AcceptResult(result); e != nil {
					return e
				}
			}
			if state.Ready && !submitted {
				protocol.TraceMark(protocol.TraceReadyShown)
				protocol.TraceMark(protocol.TracePromptSent)
				if _, e := connection.Send(protocol.PromptCommand{Text: prompt}); e != nil {
					return e
				}
				submitted = true
			}
		}
	}
}
