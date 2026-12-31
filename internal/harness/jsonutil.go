package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"strconv"

	"github.com/VBenevides/spore/internal/protocol"
)

// object is one JSON object with raw values. It keeps number text exact.
type object map[string]jsontext.Value

func parseObject(data []byte) (object, bool) {
	var out map[string]jsontext.Value
	if json.Unmarshal(data, &out) != nil || out == nil {
		return nil, false
	}
	return out, true
}

func parseTextObject(text string) (object, bool) { return parseObject([]byte(text)) }

func parseArray(data []byte) ([]jsontext.Value, bool) {
	var out []jsontext.Value
	if json.Unmarshal(data, &out) != nil || out == nil {
		return nil, false
	}
	return out, true
}

func valueString(value jsontext.Value) (string, bool) {
	if value.Kind() != '"' {
		return "", false
	}
	var out string
	if json.Unmarshal(value, &out) != nil {
		return "", false
	}
	return out, true
}

func valueBool(value jsontext.Value) (bool, bool) {
	if value.Kind() != 't' && value.Kind() != 'f' {
		return false, false
	}
	var out bool
	if json.Unmarshal(value, &out) != nil {
		return false, false
	}
	return out, true
}

func valueUint(value jsontext.Value) (uint64, bool) {
	text := string(value)
	if text == "" || text == "-0" {
		return 0, false
	}
	out, err := strconv.ParseUint(text, 10, 64)
	return out, err == nil
}

func valueInt(value jsontext.Value) (int64, bool) {
	out, err := strconv.ParseInt(string(value), 10, 64)
	return out, err == nil
}

func objectString(o object, name string) (string, bool) {
	value, ok := o[name]
	if !ok {
		return "", false
	}
	return valueString(value)
}

func objectUint(o object, name string) (uint64, bool) {
	value, ok := o[name]
	if !ok {
		return 0, false
	}
	return valueUint(value)
}

func objectObject(o object, name string) (object, bool) {
	value, ok := o[name]
	if !ok || value.Kind() != '{' {
		return nil, false
	}
	return parseObject(value)
}

func objectArray(o object, name string) ([]jsontext.Value, bool) {
	value, ok := o[name]
	if !ok || value.Kind() != '[' {
		return nil, false
	}
	return parseArray(value)
}

func mustJSON(value any) jsontext.Value {
	data, err := protocol.Encode(value)
	if err != nil {
		panic(err)
	}
	return data
}

func encodeJSON(value any) ([]byte, error) { return protocol.Encode(value) }

func decodeJSON(data []byte, out any) error { return protocol.Decode(data, out) }

// member returns one member of a JSON object without a copy of the others. The
// result shares the memory of data, so a caller only reads it. It is nil when
// data is not one valid object or has no such member.
func member(data []byte, name string) jsontext.Value {
	decoder := jsontext.NewDecoder(bytes.NewBuffer(data))
	if token, err := decoder.ReadToken(); err != nil || token.Kind() != '{' {
		return nil
	}
	var found jsontext.Value
	for decoder.PeekKind() != '}' {
		token, err := decoder.ReadToken()
		if err != nil {
			return nil
		}
		wanted := token.String() == name
		start := decoder.InputOffset()
		if err := decoder.SkipValue(); err != nil {
			return nil
		}
		if wanted {
			// Drop the colon and the space before the value.
			found = bytes.TrimLeft(data[start:decoder.InputOffset()], ": \t\r\n")
		}
	}
	if _, err := decoder.ReadToken(); err != nil {
		return nil
	}
	if _, err := decoder.ReadToken(); err != io.EOF {
		return nil
	}
	return found
}

func recordKind(record jsontext.Value) string { return readRecordHeader(record).kind }

func recordRole(record jsontext.Value) string { return readRecordHeader(record).role }

func jsonNull() jsontext.Value { return jsontext.Value("null") }

// recordString and recordUint read one member without a copy of the others.
func recordString(record jsontext.Value, name string) (string, bool) {
	value := member(record, name)
	if value == nil {
		return "", false
	}
	return valueString(value)
}

func recordUint(record jsontext.Value, name string) (uint64, bool) {
	return objectUint(object{name: member(record, name)}, name)
}
