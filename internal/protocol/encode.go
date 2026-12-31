package protocol

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"slices"
	"strconv"
	"strings"
)

// maxDepth is the deepest array and object nesting that a frame can have.
const maxDepth = 127

var errDepth = errors.New("recursion limit exceeded")

// Encode returns the wire form of value: compact JSON with object keys in byte
// order. Every frame has this form, so both ends produce equal bytes.
func Encode(value any) ([]byte, error) {
	// Invalid UTF-8 becomes U+FFFD, so one bad byte cannot stop a frame.
	data, err := json.Marshal(value, jsontext.AllowInvalidUTF8(true))
	if err != nil {
		return nil, err
	}
	return order(data)
}

// validate applies the syntax limits of a request in one pass: one value,
// unique names, bounded nesting, and numbers in range.
func validate(data []byte) error {
	dec := jsontext.NewDecoder(bytes.NewReader(data))
	for {
		token, err := dec.ReadToken()
		if err != nil {
			return err
		}
		if dec.StackDepth() > maxDepth {
			return errDepth
		}
		if token.Kind() == '0' {
			if _, err := strconv.ParseFloat(token.String(), 64); err != nil {
				return errors.New("number out of range")
			}
		}
		if dec.StackDepth() == 0 {
			break
		}
	}
	if _, err := dec.ReadToken(); err != io.EOF {
		return errors.New("trailing characters")
	}
	return nil
}

// Canonical rewrites one JSON value into the wire form.
func Canonical(data []byte) ([]byte, error) {
	dec := jsontext.NewDecoder(bytes.NewReader(data))
	out, err := appendCanonical(make([]byte, 0, len(data)), dec, 0)
	if err != nil {
		return nil, err
	}
	if _, err := dec.ReadToken(); err != io.EOF {
		return nil, errors.New("trailing characters")
	}
	return out, nil
}

func appendCanonical(out []byte, dec *jsontext.Decoder, depth int) ([]byte, error) {
	token, err := dec.ReadToken()
	if err != nil {
		return nil, err
	}
	kind := token.Kind()
	switch kind {
	case 'n':
		return append(out, "null"...), nil
	case 't':
		return append(out, "true"...), nil
	case 'f':
		return append(out, "false"...), nil
	case '"':
		return jsontext.AppendQuote(out, token.String())
	case '0':
		return appendNumber(out, token.String())
	}
	if depth >= maxDepth {
		return nil, errDepth
	}
	if kind == '[' {
		out = append(out, '[')
		for first := true; dec.PeekKind() != ']'; first = false {
			if !first {
				out = append(out, ',')
			}
			if out, err = appendCanonical(out, dec, depth+1); err != nil {
				return nil, err
			}
		}
		_, err = dec.ReadToken()
		return append(out, ']'), err
	}
	type member struct {
		name  string
		value []byte
	}
	var members []member
	for dec.PeekKind() != '}' {
		name, err := dec.ReadToken()
		if err != nil {
			return nil, err
		}
		key := name.String()
		value, err := appendCanonical(nil, dec, depth+1)
		if err != nil {
			return nil, err
		}
		members = append(members, member{key, value})
	}
	if _, err := dec.ReadToken(); err != nil {
		return nil, err
	}
	slices.SortFunc(members, func(a, b member) int { return strings.Compare(a.name, b.name) })
	out = append(out, '{')
	for i, m := range members {
		if i > 0 {
			out = append(out, ',')
		}
		if out, err = jsontext.AppendQuote(out, m.name); err != nil {
			return nil, err
		}
		out = append(append(out, ':'), m.value...)
	}
	return append(out, '}'), nil
}

// appendNumber keeps 64-bit integers exact and writes all other numbers as the
// Rust release wrote them.
func appendNumber(out []byte, text string) ([]byte, error) {
	if !strings.ContainsAny(text, ".eE") && text != "-0" {
		if _, err := strconv.ParseUint(text, 10, 64); err == nil {
			return append(out, text...), nil
		}
		if _, err := strconv.ParseInt(text, 10, 64); err == nil {
			return append(out, text...), nil
		}
	}
	number, err := strconv.ParseFloat(text, 64)
	if err != nil {
		return nil, errors.New("number out of range")
	}
	scientific := strconv.FormatFloat(number, 'e', -1, 64)
	mantissa, power, _ := strings.Cut(scientific, "e")
	exponent, err := strconv.Atoi(power)
	if err != nil {
		return nil, err
	}
	if number == 0 || exponent >= -5 && exponent <= 15 {
		plain := strconv.FormatFloat(number, 'f', -1, 64)
		if !strings.Contains(plain, ".") {
			plain += ".0"
		}
		return append(out, plain...), nil
	}
	sign := "+"
	if exponent < 0 {
		sign, exponent = "-", -exponent
	}
	return append(out, mantissa+"e"+sign+strconv.Itoa(exponent)...), nil
}
