package models

import (
	"bytes"
	"encoding/json/jsontext"
	"errors"
	"io"
	"strconv"
)

const maxValueDepth = 127

var errValue = errors.New("invalid JSON value")

// value is one node of free-form provider JSON. A missing member is null, so
// lookups chain without checks. Numbers keep their text.
type value struct{ x any }

// parseValue reads exactly one JSON value. Repeated names are an error.
func parseValue(data []byte) (value, error) {
	dec := jsontext.NewDecoder(bytes.NewReader(data))
	v, err := readValue(dec, 0)
	if err != nil {
		return value{}, err
	}
	if _, err := dec.ReadToken(); err != io.EOF {
		return value{}, errValue
	}
	return v, nil
}

func readValue(dec *jsontext.Decoder, depth int) (value, error) {
	token, err := dec.ReadToken()
	if err != nil {
		return value{}, err
	}
	switch kind := token.Kind(); kind {
	case 'n':
		return value{}, nil
	case 't', 'f':
		return value{kind == 't'}, nil
	case '"':
		return value{token.String()}, nil
	case '0':
		text := token.String()
		if _, err := strconv.ParseFloat(text, 64); err != nil {
			return value{}, errValue
		}
		return value{jsontext.Value(text)}, nil
	default:
		if depth >= maxValueDepth {
			return value{}, errDepth
		}
		if kind == '[' {
			list := []any{}
			for dec.PeekKind() != ']' {
				item, err := readValue(dec, depth+1)
				if err != nil {
					return value{}, err
				}
				list = append(list, item.x)
			}
			_, err = dec.ReadToken()
			return value{list}, err
		}
		object := map[string]any{}
		for dec.PeekKind() != '}' {
			name, err := dec.ReadToken()
			if err != nil {
				return value{}, err
			}
			key := name.String()
			item, err := readValue(dec, depth+1)
			if err != nil {
				return value{}, err
			}
			object[key] = item.x
		}
		_, err = dec.ReadToken()
		return value{object}, err
	}
}

var errDepth = errors.New("recursion limit exceeded")

// get follows object members.
func (v value) get(names ...string) value {
	for _, name := range names {
		object, _ := v.x.(map[string]any)
		v = value{object[name]}
	}
	return v
}

// has reports a present member, also a null one.
func (v value) has(name string) bool {
	object, _ := v.x.(map[string]any)
	_, ok := object[name]
	return ok
}

func (v value) isNull() bool { return v.x == nil }

func (v value) str() (string, bool) { s, ok := v.x.(string); return s, ok }

// text is the string, or "" for another type.
func (v value) text() string { s, _ := v.x.(string); return s }

func (v value) array() ([]value, bool) {
	list, ok := v.x.([]any)
	out := make([]value, len(list))
	for i, item := range list {
		out[i] = value{item}
	}
	return out, ok
}

func (v value) items() []value { out, _ := v.array(); return out }

func (v value) object() (map[string]any, bool) { o, ok := v.x.(map[string]any); return o, ok }

// uint reads a non-negative integer.
func (v value) uint() (uint64, bool) {
	number, ok := v.x.(jsontext.Value)
	if !ok {
		return 0, false
	}
	n, err := strconv.ParseUint(string(number), 10, 64)
	return n, err == nil
}

func (v value) number() uint64 { n, _ := v.uint(); return n }

// encode returns the wire form.
func (v value) encode() jsontext.Value { return mustEncode(v.x) }

// float reads any number.
func (v value) float() (float64, bool) {
	number, ok := v.x.(jsontext.Value)
	if !ok {
		return 0, false
	}
	n, err := strconv.ParseFloat(string(number), 64)
	return n, err == nil
}
