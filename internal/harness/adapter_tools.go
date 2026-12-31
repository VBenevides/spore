package harness

// The optional debugger tool. The adapter comes from a reviewed project
// command, and the whole scripted session runs inside the sandbox. The browser
// command check of browser_use is also here.

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"slices"
	"strconv"
	"strings"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// debugCommands are the commands that a scripted debug session may send.
var debugCommands = []string{"initialize", "launch", "attach", "setBreakpoints", "setExceptionBreakpoints",
	"configurationDone", "threads", "stackTrace", "scopes", "variables", "continue", "next", "stepIn", "stepOut",
	"disconnect", "evaluate"}

const adapterDefaultTimeoutMS = 10_000

// Debugger runs one scripted Debug Adapter Protocol session.
type Debugger struct{ config *Config }

// NewDebugger builds the debugger tool.
func NewDebugger(config *Config) *Debugger { return &Debugger{config} }

// Definition of the debugger tool.
func (*Debugger) Definition() models.ToolDefinition {
	commands := string(mustJSON(debugCommands))
	return models.ToolDefinition{
		Name:        "debugger",
		Description: "Optional scripted Debug Adapter Protocol session. The adapter must be a reviewed project command. Each call starts a fresh bounded adapter inside the sandbox and sends the listed requests in order. Evaluation is code execution and needs EXEC permission. One call cannot continue a previous adapter session.",
		Parameters: jsontext.Value(`{"type":"object","additionalProperties":false,"required":["adapter","requests"],"properties":{"configuration":{"type":"string"},"adapter":{"type":"string"},"timeout_ms":{"type":"integer","minimum":1,"maximum":` +
			strconv.Itoa(sandbox.MaxCommandTimeoutMS) + `},"requests":{"type":"array","minItems":1,"maxItems":` + strconv.Itoa(sandbox.MaxDebugRequests) +
			`,"items":{"type":"object","additionalProperties":false,"required":["command"],"properties":{"command":{"type":"string","enum":` +
			commands + `},"arguments":{"type":"object"}}}}}}`),
	}
}

// ReadOnly is false: a debug adapter can start a target process.
func (*Debugger) ReadOnly() bool { return false }

// members returns the members of a JSON object, or nil for another value.
func members(value jsontext.Value) map[string]jsontext.Value {
	var out map[string]jsontext.Value
	if value.Kind() != '{' || json.Unmarshal(value, &out) != nil {
		return nil
	}
	return out
}

func stringMember(object map[string]jsontext.Value, name string) (string, bool) {
	var text string
	raw := object[name]
	if raw.Kind() != '"' || json.Unmarshal(raw, &text) != nil {
		return "", false
	}
	return text, true
}

func validExpression(text string, ok bool) bool {
	return ok && strings.TrimSpace(text) != "" && len(text) <= sandbox.MaxBrowserTextBytes
}

func checkDebugRequests(requests []jsontext.Value) error {
	if len(requests) == 0 || len(requests) > sandbox.MaxDebugRequests {
		return questionDenied("debug session needs 1 to 24 requests")
	}
	for _, request := range requests {
		object := members(request)
		command, ok := stringMember(object, "command")
		if !ok {
			return questionDenied("each debug request needs a command")
		}
		if !slices.Contains(debugCommands, command) {
			return questionDenied("debug command " + command + " is not allowed")
		}
		arguments, present := object["arguments"]
		if present && arguments.Kind() != '{' && arguments.Kind() != 'n' {
			return questionDenied("debug request arguments must be an object")
		}
		if command == "evaluate" && !validExpression(stringMember(members(arguments), "expression")) {
			return questionDenied("evaluate needs an expression of 1 to 4096 characters")
		}
	}
	return nil
}

func checkBrowserFields(object map[string]jsontext.Value) error {
	name, ok := stringMember(object, "command")
	if !ok {
		return errors.New("each browser command needs a name")
	}
	if !slices.Contains(sandbox.BrowserCommands, name) {
		return errors.New("browser command " + name + " is not allowed")
	}
	for key := range object {
		if !slices.Contains([]string{"command", "url", "selector", "text", "path", "milliseconds"}, key) {
			return errors.New("browser command field " + key + " is not allowed")
		}
	}
	nonEmpty := func(key string) bool {
		text, ok := stringMember(object, key)
		return ok && text != ""
	}
	text, hasText := stringMember(object, "text")
	switch {
	case name == "navigate" && !nonEmpty("url"):
		return errors.New("navigate needs a URL")
	case (name == "click" || name == "type") && !nonEmpty("selector"):
		return errors.New(name + " needs a selector")
	case name == "type" && (!hasText || len(text) > sandbox.MaxBrowserTextBytes):
		return errors.New("type needs text of at most 4096 characters")
	case name == "evaluate" && !validExpression(text, hasText):
		return errors.New("evaluate needs an expression of 1 to 4096 characters")
	case name == "screenshot":
		if path, ok := stringMember(object, "path"); !ok || path == "" || len(path) > 1024 {
			return errors.New("screenshot needs a path")
		}
	case name == "wait":
		if value, err := strconv.ParseUint(string(object["milliseconds"]), 10, 64); err != nil || value > 10_000 {
			return errors.New("wait needs 0 to 10000 milliseconds")
		}
	}
	return nil
}

// adapterOperation checks the deadline and resolves the reviewed adapter.
func adapterOperation(config *Config, family, label, configuration, adapter string, timeoutMS uint64) (sandbox.Operation, error) {
	var none sandbox.Operation
	if timeoutMS == 0 || timeoutMS > sandbox.MaxCommandTimeoutMS {
		return none, questionDenied(label + " timeout must be 1 through " + strconv.Itoa(sandbox.MaxCommandTimeoutMS) + " milliseconds")
	}
	command, err := config.ProjectCommand(configuration, family, adapter)
	if err != nil {
		if _, ok := errors.AsType[*sandbox.Error](err); ok {
			return none, err
		}
		return none, questionDenied(err.Error())
	}
	return sandbox.Operation{Program: command.Program(), Arguments: command.Arguments(), TimeoutMS: timeoutMS}, nil
}

// Execute runs the debug session and returns its responses and events.
func (d *Debugger) Execute(ctx context.Context, data jsontext.Value, environment sandbox.Environment) (string, error) {
	arguments := struct {
		protocol.Closed
		Configuration string           `json:"configuration" wire:"default"`
		Adapter       string           `json:"adapter"`
		Requests      []jsontext.Value `json:"requests"`
		TimeoutMS     uint64           `json:"timeout_ms" wire:"default"`
	}{Configuration: ".spore/commands.json", TimeoutMS: adapterDefaultTimeoutMS}
	if err := protocol.Decode(data, &arguments); err != nil {
		return "", questionDenied(err.Error())
	}
	if err := checkDebugRequests(arguments.Requests); err != nil {
		return "", err
	}
	operation, err := adapterOperation(d.config, "debug", "debug", arguments.Configuration, arguments.Adapter, arguments.TimeoutMS)
	if err != nil {
		return "", err
	}
	operation.Kind, operation.Messages = sandbox.OpDebug, arguments.Requests
	output, err := environment.Execute(ctx, operation)
	return output.Stdout, err
}
