package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"
	"unicode"
)

// Request is one JSON-RPC request.
type Request struct {
	JSONRPC string
	ID      string
	Command Command
}

type commandDecoder func(params jsontext.Value) (Command, error)

func newUnit[T Command]() commandDecoder {
	return func(params jsontext.Value) (Command, error) {
		var command T
		if params != nil && params.Kind() != 'n' {
			return nil, fmt.Errorf("%s takes no params", command.Method())
		}
		return command, nil
	}
}

func newCommand[T Command]() commandDecoder {
	return func(params jsontext.Value) (Command, error) {
		var command T
		if params.Kind() != '{' {
			return nil, fmt.Errorf("%s needs a params object", command.Method())
		}
		if err := Decode(params, &command); err != nil {
			return nil, err
		}
		return command, nil
	}
}

func invalid(message string) error { return errors.New("invalid protocol request: " + message) }

// DecodeRequest reads and validates one request frame.
func DecodeRequest(frame []byte) (Request, error) {
	if err := validate(frame); err != nil {
		return Request{}, err
	}
	var envelope struct {
		JSONRPC string         `json:"jsonrpc"`
		ID      string         `json:"id"`
		Method  string         `json:"method"`
		Params  jsontext.Value `json:"params" wire:"default"`
	}
	if err := Decode(frame, &envelope); err != nil {
		return Request{}, err
	}
	decoder, ok := commands[envelope.Method]
	if !ok {
		return Request{}, fmt.Errorf("unknown method %q", envelope.Method)
	}
	command, err := decoder()(envelope.Params)
	if err != nil {
		return Request{}, err
	}
	if envelope.JSONRPC != "2.0" || !isBounded(envelope.ID, 128) {
		return Request{}, invalid("expected JSON-RPC 2.0 and a bounded string id")
	}
	if err := validateCommand(command); err != nil {
		return Request{}, err
	}
	return Request{envelope.JSONRPC, envelope.ID, command}, nil
}

// MarshalJSON writes the request. A command without fields has no params.
func (r Request) MarshalJSON() ([]byte, error) {
	message := struct {
		JSONRPC string  `json:"jsonrpc"`
		ID      string  `json:"id"`
		Method  string  `json:"method"`
		Params  Command `json:"params,omitzero"`
	}{r.JSONRPC, r.ID, r.Command.Method(), r.Command}
	// Only a unit command equals the empty value of its decoder.
	if unit, err := commands[message.Method]()(nil); err == nil && unit != nil {
		message.Params = nil
	}
	return Encode(message)
}

// MarshalJSON writes the action as the params.
func (c APIProxyCommand) MarshalJSON() ([]byte, error) { return json.Marshal(c.Action) }

// UnmarshalJSON reads the params as the action.
func (c *APIProxyCommand) UnmarshalJSON(data []byte) error { return c.Action.UnmarshalJSON(data) }

// MarshalJSON writes the update as the params.
func (c ApplySettingsCommand) MarshalJSON() ([]byte, error) { return json.Marshal(c.Update) }

// UnmarshalJSON reads the params as the update.
func (c *ApplySettingsCommand) UnmarshalJSON(data []byte) error { return c.Update.UnmarshalJSON(data) }

var (
	invalidSession = func(s *string) bool { return s != nil && !ValidDisplaySession(*s) }
	validBackends  = []string{"none", "bubblewrap", "docker", "podman"}
)

func isText(value string, max int) bool {
	return !isBlank(value) && len(value) <= max && !strings.ContainsRune(value, 0)
}

func validFallbackRoute(route string) bool {
	provider, model, ok := strings.Cut(route, "/")
	return ok && provider != "" && model != "" && len(route) <= 512 && !strings.ContainsFunc(route, unicode.IsControl)
}

func isLowerHex(value string) bool {
	return !strings.ContainsFunc(value, func(r rune) bool {
		return (r < '0' || r > '9') && (r < 'a' || r > 'f')
	})
}

func account(provider, id string) error {
	if !validProvider(provider) || !validAccountID(id) {
		return invalid("invalid account identity")
	}
	return nil
}

func validateCommand(command Command) error {
	sessions := ValidDisplaySession
	check := func(ok bool, message string) error {
		if ok {
			return nil
		}
		return invalid(message)
	}
	switch c := command.(type) {
	case InitializeCommand:
		if c.Version != Version {
			return invalid(fmt.Sprintf("unsupported protocol version %d", c.Version))
		}
	case ApplySettingsCommand:
		if err := c.Update.Validate(); err != nil {
			return invalid(err.Error())
		}
	case InstallExtensionCommand:
		return check(slices.Contains(ExtensionNames, c.Name), "unknown extension")
	case ExecCommand:
		return check(isText(c.Command, 16_384), "invalid exec command")
	case BtwCommand:
		if !isText(c.Text, 262_144) {
			return invalid("invalid btw text")
		}
		return check(!invalidSession(c.Session), "invalid btw session identity")
	case RequestCommand:
		return check(isText(c.Text, 262_144), "invalid request text")
	case ReadTasksCommand:
		return check(sessions(c.Session), "invalid task session identity")
	case SteerCommand:
		return c.Validate()
	case UpdateTasksCommand:
		return c.Validate()
	case ApproveToolCommand:
		return check(sessions(c.Session) && isASCIIName(c.ID, 128) && !strings.Contains(c.ID, "_") &&
			len(c.Digest) == 64 && isLowerHex(c.Digest), "invalid tool approval identity")
	case AnswerQuestionCommand:
		return c.Validate()
	case JobsCommand:
		return check(sessions(c.Session), "invalid job session identity")
	case ListJobsCommand:
		return check(!invalidSession(c.Session), "invalid listed session identity")
	case ListAgentsCommand:
		return check(!invalidSession(c.Session), "invalid listed session identity")
	case JobOutputCommand:
		return check(sessions(c.Session) && sessions(c.ID), "invalid job output identity")
	case JobCancelCommand:
		return check(sessions(c.Session) && sessions(c.ID), "invalid job cancel identity")
	case AgentDetailCommand:
		return check(sessions(c.Session) && sessions(c.Agent), "invalid agent detail identity")
	case SetFavoriteCommand:
		return check(sessions(c.Session) && c.PromptID != 0, "invalid favorite identity")
	case BranchSessionCommand:
		return check(sessions(c.Session) && c.Page != 0 && (c.Name == nil || validLabel(*c.Name)), "invalid branch request")
	case RewindSessionCommand:
		return check(sessions(c.Session) && c.Page != 0, "invalid rewind request")
	case DeleteSessionCommand:
		return check(sessions(c.Session) && !invalidSession(c.Target), "invalid trash session identity")
	case RestoreSessionCommand:
		return check(sessions(c.Session), "invalid trash session identity")
	case SessionTreeCommand:
		return check(sessions(c.Session), "invalid session tree identity")
	case ReadFavoriteCommand:
		return check(sessions(c.Session) && (c.PromptID == nil || *c.PromptID != 0) &&
			(c.Direction == 1 || c.Direction == -1), "invalid favorite query")
	case SetModeCommand:
		return check(slices.Contains([]string{"plan", "exec", "ask", "act"}, c.Mode), "invalid tool mode")
	case SetSandboxCommand:
		return check(c.Backend == nil || !c.Reset && slices.Contains(validBackends, *c.Backend), "invalid sandbox backend")
	case SetFallbackCommand:
		return check(c.Route == nil || validFallbackRoute(*c.Route), "invalid fallback route")
	case ListAccountsCommand:
		return check(c.Provider == nil || validProvider(*c.Provider), "invalid account provider")
	case SelectAccountCommand:
		return account(c.Provider, c.AccountID)
	case LogoutAccountCommand:
		return account(c.Provider, c.AccountID)
	case MoveAccountCommand:
		if err := account(c.Provider, c.AccountID); err != nil {
			return err
		}
		return check(c.Delta == 1 || c.Delta == -1, "invalid account move")
	}
	return nil
}
