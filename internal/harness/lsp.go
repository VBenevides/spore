package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	lspMaxQueryBytes   = 256
	lspMaxNewNameBytes = 256
)

// Lsp is the bounded language-server tool.
type Lsp struct{ config *Config }

// NewLsp builds the lsp tool.
func NewLsp(config *Config) *Lsp { return &Lsp{config} }

var lspActions = []string{"definition", "references", "hover", "symbols", "document_symbols",
	"diagnostics", "implementation", "type_definition", "signature_help", "workspace_symbols",
	"formatting", "rename"}

// Definition of the lsp tool.
func (*Lsp) Definition() models.ToolDefinition {
	return models.ToolDefinition{
		Name:        "lsp",
		Description: "Bounded LSP code intelligence. Actions: definition, references, hover, document_symbols (alias symbols), diagnostics, implementation, type_definition, signature_help, workspace_symbols (query), formatting, and rename (new_name). Requires a reviewed project command and execution permission. Positions use zero-based UTF-16 units. Requests in one environment reuse a bounded language server per workspace and command until an idle timeout or environment shutdown, and every request sends current disk text. formatting returns edits only. rename is a preview: it validates new_name and workspace-relative file paths, returns a bounded change map, and never applies edits; file writes remain a separate reviewed verified-edit action. Results are capped and rejected when oversized or malformed.",
		Parameters: jsontext.Value(`{"type":"object","additionalProperties":false,"required":["server","path","language","action"],"properties":{` +
			`"configuration":{"type":"string"},"server":{"type":"string"},"path":{"type":"string"},"language":{"type":"string"},` +
			`"action":{"type":"string","enum":` + string(mustJSON(lspActions)) + `},` +
			`"line":{"type":"integer","minimum":0},"character":{"type":"integer","minimum":0},` +
			`"query":{"type":"string","description":"workspace_symbols query; 1-256 bytes, no control characters"},` +
			`"new_name":{"type":"string","description":"rename preview identifier; 1-256 bytes, no control characters"}}}`),
	}
}

// ReadOnly is false: a language-server process can run builds or mutate files.
func (*Lsp) ReadOnly() bool { return false }

func trimmedWithoutControl(text string) bool {
	return strings.TrimSpace(text) == text && !strings.ContainsFunc(text, unicode.IsControl)
}

func validLspAction(action string) bool {
	return action == "definition" || action == "references" || action == "hover" ||
		action == "symbols" || action == "document_symbols" || action == "diagnostics" ||
		action == "implementation" || action == "type_definition" || action == "signature_help" ||
		action == "workspace_symbols" || action == "formatting" || action == "rename"
}

// Execute runs one bounded LSP request through the environment.
func (l *Lsp) Execute(ctx context.Context, data jsontext.Value, environment sandbox.Environment) (string, error) {
	var arguments struct {
		protocol.Closed
		Configuration string `json:"configuration" wire:"default"`
		Server        string `json:"server"`
		Path          string `json:"path"`
		Language      string `json:"language"`
		Action        string `json:"action"`
		Line          uint32 `json:"line" wire:"default"`
		Character     uint32 `json:"character" wire:"default"`
		Query         string `json:"query" wire:"default"`
		NewName       string `json:"new_name" wire:"default"`
	}
	arguments.Configuration = ".spore/commands.json"
	if err := protocol.Decode(data, &arguments); err != nil {
		return "", questionDenied(err.Error())
	}
	if !validLspAction(arguments.Action) {
		return "", questionDenied("unknown variant `" + arguments.Action + "`")
	}
	switch arguments.Action {
	case "rename":
		if arguments.NewName == "" || !trimmedWithoutControl(arguments.NewName) || len(arguments.NewName) > lspMaxNewNameBytes {
			return "", questionDenied("rename requires a trimmed new_name of 1-256 bytes without control characters")
		}
		if arguments.Query != "" {
			return "", questionDenied("query is only valid for workspace_symbols")
		}
	case "workspace_symbols":
		if arguments.Query == "" || !trimmedWithoutControl(arguments.Query) || len(arguments.Query) > lspMaxQueryBytes {
			return "", questionDenied("workspace_symbols requires a trimmed query of 1-256 bytes without control characters")
		}
		if arguments.NewName != "" {
			return "", questionDenied("new_name is only valid for rename")
		}
	default:
		if arguments.Query != "" {
			return "", questionDenied("query is only valid for workspace_symbols")
		}
		if arguments.NewName != "" {
			return "", questionDenied("new_name is only valid for rename")
		}
	}
	command, err := l.config.ProjectCommand(arguments.Configuration, "lsp", arguments.Server)
	if err != nil {
		if _, ok := errors.AsType[*sandbox.Error](err); ok {
			return "", err
		}
		return "", questionDenied(err.Error())
	}
	action := arguments.Action
	if action == "symbols" {
		action = "document_symbols"
	}
	output, err := environment.Execute(ctx, sandbox.Operation{
		Kind: sandbox.OpLSP, Path: arguments.Path, Program: command.Program(),
		Arguments: command.Arguments(), Language: arguments.Language, Action: action,
		Line: arguments.Line, Character: arguments.Character, Query: arguments.Query,
		NewName: arguments.NewName,
	})
	if err != nil {
		return "", err
	}
	if output.ExitCode != 0 {
		return "", webFailed("language server failed: " + output.Stderr)
	}
	if output.Stderr != "" {
		result, ok := parseObject([]byte(output.Stdout))
		if !ok {
			return "", webFailed("invalid LSP output")
		}
		result["server_stderr"] = mustJSON(output.Stderr)
		return string(mustJSON(result)), nil
	}
	return output.Stdout, nil
}
