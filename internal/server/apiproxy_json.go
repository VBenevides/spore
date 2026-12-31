package server

// Raw JSON helpers keep number text and schema values exact.

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strconv"

	"github.com/VBenevides/spore/internal/protocol"
)

type jsonObject map[string]jsontext.Value

func parseJSONObject(data []byte) (jsonObject, bool) {
	var out map[string]jsontext.Value
	if json.Unmarshal(data, &out) != nil || out == nil {
		return nil, false
	}
	return out, true
}

func parseJSONArray(data []byte) ([]jsontext.Value, bool) {
	var out []jsontext.Value
	if json.Unmarshal(data, &out) != nil || out == nil {
		return nil, false
	}
	return out, true
}

func jsonStringValue(value jsontext.Value) (string, bool) {
	if len(value) == 0 || value.Kind() != '"' {
		return "", false
	}
	var out string
	if json.Unmarshal(value, &out) != nil {
		return "", false
	}
	return out, true
}

func jsonBoolValue(value jsontext.Value) (bool, bool) {
	if len(value) == 0 || value.Kind() != 't' && value.Kind() != 'f' {
		return false, false
	}
	var out bool
	if json.Unmarshal(value, &out) != nil {
		return false, false
	}
	return out, true
}

func jsonUintValue(value jsontext.Value) (uint64, bool) {
	text := string(value)
	if text == "" || text == "-0" {
		return 0, false
	}
	out, err := strconv.ParseUint(text, 10, 64)
	return out, err == nil
}

func fieldValue(object jsonObject, name string) jsontext.Value {
	if object == nil {
		return jsontext.Value("null")
	}
	if value, ok := object[name]; ok {
		return value
	}
	return jsontext.Value("null")
}

func arrayField(object jsonObject, name string) ([]jsontext.Value, bool) {
	if object == nil {
		return nil, false
	}
	value, ok := object[name]
	if !ok || value.Kind() != '[' {
		return nil, false
	}
	return parseJSONArray(value)
}

func fieldString(object jsonObject, name string) (string, bool) {
	if object == nil {
		return "", false
	}
	value, ok := object[name]
	if !ok {
		return "", false
	}
	return jsonStringValue(value)
}

func mustJSONText(value any) jsontext.Value {
	data, err := protocol.Encode(value)
	if err != nil {
		panic(err)
	}
	return data
}

// validJSONText enforces the serde_json recursion limit of 128.
func validJSONText(data []byte) bool {
	if !jsontext.Value(data).IsValid() {
		return false
	}
	decoder := jsontext.NewDecoder(bytes.NewReader(data))
	for {
		token, err := decoder.ReadToken()
		if err != nil {
			return false
		}
		if decoder.StackDepth() > 128 {
			return false
		}
		if decoder.StackDepth() == 0 {
			return true
		}
		_ = token
	}
}
