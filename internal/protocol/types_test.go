package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"
)

func round[T any](body string) (string, error) {
	var value T
	if err := Decode([]byte(body), &value); err != nil {
		return "", err
	}
	data, err := Encode(value)
	return string(data), err
}

func TestTypesMatchRust(t *testing.T) {
	rounds := map[string]func(string) (string, error){
		"account": round[AccountSummary], "usage": round[UsageAccount], "job": round[JobSummary],
		"entry": round[JobEntry], "agent": round[AgentSummary], "message": round[AgentMessage],
		"page": round[Page], "snapshot": round[SettingsSnapshot], "proxy": round[ProxyConfig],
		"extensions": round[ExtensionPreferences],
		"parse": func(body string) (string, error) {
			var words []string
			if err := json.Unmarshal([]byte(body), &words); err != nil {
				return "", err
			}
			action, err := ParseProxyAction(words)
			var out any = action
			if err != nil {
				out = err.Error()
			}
			data, err := Encode(out)
			return string(data), err
		},
	}
	fixtures(t, "types.txt", func(input string) (string, error) {
		name, body, _ := strings.Cut(input, " ")
		return rounds[name](body)
	})
}

func TestTaskBoardsMatchRust(t *testing.T) {
	fixtures(t, "boards.txt", func(input string) (string, error) {
		var c struct {
			Board  jsontext.Value `json:"board"`
			Change jsontext.Value `json:"change"`
		}
		if err := json.Unmarshal([]byte(input), &c); err != nil {
			t.Fatal(err)
		}
		var board TaskBoard
		var change TaskChange
		var out any
		if Decode(c.Board, &board) == nil && change.UnmarshalJSON(c.Change) == nil {
			if next, err := board.Apply(change); err != nil {
				out = err.Error()
			} else {
				out = next
			}
		}
		data, err := Encode(out)
		return string(data), err
	})
}

func TestSettingsMetadataMatchesRust(t *testing.T) {
	fixtures(t, "meta.txt", func(key string) (string, error) {
		data, err := Encode(map[string]any{
			"key": key, "kind": Kind(key), "description": Description(key), "title": Title(key),
			"max_length": MaxLength(key), "order": Order(key), "default": DefaultValue(key),
			"group": Group(key), "choices": Choices(key),
			"restart": len(RestartKeys(map[string]jsontext.Value{key: nil})) > 0,
		})
		return string(data), err
	})
}

func TestSettingsValidationMatchesRust(t *testing.T) {
	fixtures(t, "settings.txt", func(input string) (string, error) {
		request, err := DecodeRequest([]byte(input))
		if err != nil {
			return "", err
		}
		data, err := Encode(request)
		return string(data), err
	})
}

func TestValuesMatchRust(t *testing.T) {
	fixtures(t, "values.txt", func(input string) (string, error) {
		data, err := Canonical([]byte(input))
		return string(data), err
	})
}

// Rust kept the last value of a repeated name in free-form JSON. Go rejects it.
func TestDuplicateNamesAreRejected(t *testing.T) {
	frame := `{"jsonrpc":"2.0","id":"1","method":"apply_settings","params":{"revision":1,"changes":{"adhd":true,"adhd":false}}}`
	if _, err := DecodeRequest([]byte(frame)); err == nil {
		t.Fatal("a repeated name was accepted")
	}
}
