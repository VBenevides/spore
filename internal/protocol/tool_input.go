package protocol

import (
	"strings"
	"unicode"
	"unicode/utf8"

	"encoding/json/jsontext"
	"encoding/json/v2"
)

// Tool cards label what a call received and what it returned.
const (
	InputLabel  = "input: "
	OutputLabel = "output: "
)

// toolInputLimit is the number of input characters that a card shows.
const toolInputLimit = 200

// ShownInputKey carries the input line in the arguments that a server forwards,
// which keep only some fields.
const ShownInputKey = "shown_input"

// ShownInput is the input line of a card for forwarded or complete arguments.
func ShownInput(name string, arguments jsontext.Value) string {
	if line, ok := str(field(arguments, ShownInputKey)); ok {
		return line
	}
	return ToolInput(name, arguments)
}

// UnquoteCommand returns a browser command that a model sent as quoted JSON as
// the object that it holds. Other values stay as they are.
func UnquoteCommand(command jsontext.Value) jsontext.Value {
	if text, ok := str(command); ok {
		if value := jsontext.Value(strings.TrimSpace(text)); value.Kind() == '{' && value.IsValid() {
			return value
		}
	}
	return command
}

// ToolDetail is the part of the input that a card header shows.
func ToolDetail(name string, arguments jsontext.Value) string {
	// A browser command is not a shell command, and can hold typed text.
	if name == "browser_use" {
		return ""
	}
	input := object(arguments)
	if command := input["command"]; command.Kind() == '"' {
		return " $ " + strOr(command, "")
	}
	if path := input["path"]; path.Kind() == '"' {
		return " " + strOr(path, "")
	}
	return ""
}

// ToolInput is the input line of a card: the arguments on one line, cut to 200
// characters. It is empty when the header already shows all of the input.
func ToolInput(name string, arguments jsontext.Value) string {
	input := object(arguments)
	if len(input) == 0 || name != "browser_use" && len(input) == 1 && (strOr(input["command"], "") != "" || strOr(input["path"], "") != "") {
		return ""
	}
	shown := arguments.Clone()
	if name == "browser_use" || name == "browser" {
		shown = hideTypedText(input, shown)
	}
	if name == "computer_use" && input["text"] != nil {
		input["text"] = jsontext.Value(`"[hidden]"`)
		shown = marshalShown(input)
	}
	if shown.Compact() != nil {
		return ""
	}
	line := strings.Map(func(r rune) rune {
		if unicode.IsControl(r) {
			return ' '
		}
		return r
	}, string(shown))
	if utf8.RuneCountInString(line) > toolInputLimit {
		line = string([]rune(line)[:toolInputLimit]) + "..."
	}
	return InputLabel + line
}

// hideTypedText keeps what the browser types off the screen. It can be a
// password.
func hideTypedText(input map[string]jsontext.Value, arguments jsontext.Value) jsontext.Value {
	hid := false
	hide := func(value jsontext.Value) jsontext.Value {
		command := object(value)
		if strOr(command["command"], "") != "type" || command["text"] == nil {
			return value
		}
		command["text"], hid = jsontext.Value(`"[hidden]"`), true
		return marshalShown(command)
	}
	// browser_use has one command, and browser has a list of them.
	if command := input["command"]; command != nil {
		command = UnquoteCommand(command)
		if text, ok := str(command); ok && strings.Contains(text, "type") {
			// Broken JSON can still hold the typed text.
			command, hid = jsontext.Value(`"[hidden]"`), true
		}
		input["command"] = hide(command)
	}
	if commands, ok := array(input["commands"]); ok {
		for i := range commands {
			commands[i] = hide(commands[i])
		}
		input["commands"] = marshalShown(commands)
	}
	if !hid {
		return arguments
	}
	return marshalShown(input)
}

// marshalShown shows nothing rather than the text that it could not hide.
func marshalShown(value any) jsontext.Value {
	out, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return jsontext.Value(`{}`)
	}
	return out
}
