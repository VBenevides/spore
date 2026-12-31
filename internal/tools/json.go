// JSON helpers for tool arguments. Numbers keep their exact text, so a whole
// number check matches serde_json and does not round large values.
package tools

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strconv"

	"github.com/VBenevides/spore/internal/sandbox"
)

type jmap map[string]jsontext.Value

func jsonParseObject(value jsontext.Value) (jmap, bool) {
	if len(value) == 0 || value.Kind() != '{' {
		return nil, false
	}
	var out map[string]jsontext.Value
	if json.Unmarshal(value, &out) != nil {
		return nil, false
	}
	if out == nil {
		out = map[string]jsontext.Value{}
	}
	return jmap(out), true
}

func jsonParseArray(value jsontext.Value) ([]jsontext.Value, bool) {
	if len(value) == 0 || value.Kind() != '[' {
		return nil, false
	}
	var out []jsontext.Value
	if json.Unmarshal(value, &out) != nil {
		return nil, false
	}
	if out == nil {
		out = []jsontext.Value{}
	}
	return out, true
}

func jsonAsString(value jsontext.Value) (string, bool) {
	if len(value) == 0 || value.Kind() != '"' {
		return "", false
	}
	var out string
	if json.Unmarshal(value, &out) != nil {
		return "", false
	}
	return out, true
}

func jsonAsBool(value jsontext.Value) (bool, bool) {
	if string(value) == "true" {
		return true, true
	}
	if string(value) == "false" {
		return false, true
	}
	return false, false
}

// jsonWholeDigits reports a JSON number that writes only ASCII digits.
func jsonWholeDigits(value jsontext.Value) (uint64, bool) {
	if len(value) == 0 {
		return 0, false
	}
	for _, b := range value {
		if b < '0' || b > '9' {
			return 0, false
		}
	}
	number, err := strconv.ParseUint(string(value), 10, 64)
	return number, err == nil
}

func jsonAsUint(value jsontext.Value) (uint64, bool) {
	return jsonWholeDigits(value)
}

func jsonAsInt64(value jsontext.Value) (int64, bool) {
	if len(value) == 0 {
		return 0, false
	}
	partial := 0
	if value[0] == '-' {
		partial = 1
	}
	if partial == len(value) {
		return 0, false
	}
	for _, b := range value[partial:] {
		if b < '0' || b > '9' {
			return 0, false
		}
	}
	number, err := strconv.ParseInt(string(value), 10, 64)
	return number, err == nil
}

func jsonStringArray(value jsontext.Value) ([]string, bool) {
	items, ok := jsonParseArray(value)
	if !ok {
		return nil, false
	}
	out := make([]string, 0, len(items))
	for _, item := range items {
		text, ok := jsonAsString(item)
		if !ok {
			return nil, false
		}
		out = append(out, text)
	}
	return out, true
}

func jsonStringValue(text string) jsontext.Value {
	data, _ := json.Marshal(text, json.Deterministic(true))
	return data
}

func jsonNumberValue(number uint64) jsontext.Value {
	return jsontext.Value(strconv.FormatUint(number, 10))
}

func jsonBoolValue(value bool) jsontext.Value {
	if value {
		return jsontext.Value("true")
	}
	return jsontext.Value("false")
}

func jsonArrayValue(items []jsontext.Value) jsontext.Value {
	if items == nil {
		items = []jsontext.Value{}
	}
	data, _ := json.Marshal(items, json.Deterministic(true))
	return data
}

func marshalJSON(value any) string {
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return ""
	}
	return string(data)
}

func denied(message string) error {
	return &sandbox.Error{Kind: sandbox.KindDenied, Message: message}
}

func failed(message string) error {
	return &sandbox.Error{Kind: sandbox.KindFailed, Message: message}
}

// rustQuote renders a string as Rust's Debug formatting does, for messages.
func rustQuote(text string) string {
	out := []byte{'"'}
	for _, r := range text {
		switch r {
		case '"':
			out = append(out, '\\', '"')
		case '\\':
			out = append(out, '\\', '\\')
		case '\n':
			out = append(out, '\\', 'n')
		case '\r':
			out = append(out, '\\', 'r')
		case '\t':
			out = append(out, '\\', 't')
		case 0:
			out = append(out, '\\', '0')
		default:
			if r < 0x20 {
				out = append(out, []byte("\\u{"+strconv.FormatInt(int64(r), 16)+"}")...)
			} else {
				out = append(out, []byte(string(r))...)
			}
		}
	}
	out = append(out, '"')
	return string(out)
}

func mapKeysSorted(m jmap) []string {
	keys := make([]string, 0, len(m))
	for key := range m {
		keys = append(keys, key)
	}
	for i := 1; i < len(keys); i++ {
		for j := i; j > 0 && keys[j] < keys[j-1]; j-- {
			keys[j], keys[j-1] = keys[j-1], keys[j]
		}
	}
	return keys
}
