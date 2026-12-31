package sandbox

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"unicode"
)

// rawObject decodes a JSON object without losing number tokens or order.
func rawObject(data []byte) (map[string]jsontext.Value, bool) {
	if !jsontext.Value(data).IsValid() {
		return nil, false
	}
	var object map[string]jsontext.Value
	if err := json.Unmarshal(data, &object); err != nil || object == nil {
		return nil, false
	}
	return object, true
}

func rawObjectValue(value jsontext.Value, what string) (map[string]jsontext.Value, error) {
	object, ok := rawObject(value)
	if !ok {
		return nil, failed("invalid " + what + " payload")
	}
	return object, nil
}

func rawString(value jsontext.Value) (string, bool) {
	if value.Kind() != '"' {
		return "", false
	}
	var text string
	if json.Unmarshal(value, &text) != nil {
		return "", false
	}
	return text, true
}

func rawUint64(value jsontext.Value) (uint64, bool) {
	if value.Kind() != '0' {
		return 0, false
	}
	var number uint64
	if json.Unmarshal(value, &number) != nil {
		return 0, false
	}
	return number, true
}

func rawInt64(value jsontext.Value) (int64, bool) {
	if value.Kind() != '0' {
		return 0, false
	}
	var number int64
	if json.Unmarshal(value, &number) != nil {
		return 0, false
	}
	return number, true
}

func rawBool(value jsontext.Value) (bool, bool) {
	switch value.Kind() {
	case 't':
		return true, true
	case 'f':
		return false, true
	}
	return false, false
}

func rawArray(value jsontext.Value) ([]jsontext.Value, bool) {
	if value.Kind() != '[' {
		return nil, false
	}
	var items []jsontext.Value
	if json.Unmarshal(value, &items) != nil {
		return nil, false
	}
	return items, true
}

func rawClone(value jsontext.Value) jsontext.Value {
	if value == nil {
		return nil
	}
	return value.Clone()
}

func rawValue(value any) (jsontext.Value, error) {
	data, err := json.Marshal(value, json.Deterministic(true))
	return jsontext.Value(data), err
}

func hasControl(text string) bool {
	for _, r := range text {
		if unicode.IsControl(r) {
			return true
		}
	}
	return false
}
