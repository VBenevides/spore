package protocol

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"sync"
	"unicode/utf8"
)

var measureBuffers = sync.Pool{New: func() any { return new(bytes.Buffer) }}

// measureBufferBytes bounds the buffers that stay in the pool.
const measureBufferBytes = 1 << 20

// EncodedLen returns the byte and character lengths of Encode(value) without
// building it. Member order does not change a length, so only numbers differ
// from the output of json.Marshal.
func EncodedLen(value any) (size, chars int, err error) {
	buffer := measureBuffers.Get().(*bytes.Buffer)
	defer func() {
		if buffer.Cap() <= measureBufferBytes {
			buffer.Reset()
			measureBuffers.Put(buffer)
		}
	}()
	if err := json.MarshalWrite(buffer, value, jsontext.AllowInvalidUTF8(true)); err != nil {
		return 0, 0, err
	}
	data := buffer.Bytes()
	change, err := canonicalChange(data)
	if err != nil {
		return 0, 0, err
	}
	return len(data) + change, utf8.RuneCount(data) + change, nil
}

// canonicalChange is the length that the wire form of compact JSON gains. It
// keeps the depth limit of Encode.
func canonicalChange(data []byte) (int, error) {
	change, depth := 0, 0
	var scratch [32]byte
	for i := 0; i < len(data); {
		switch c := data[i]; {
		case c == '"':
			o := orderer{in: data, at: i}
			i = o.stringEnd()
			continue
		case c == '{' || c == '[':
			if depth >= maxDepth {
				return 0, errDepth
			}
			depth++
		case c == '}' || c == ']':
			depth--
		case c == '-' || c >= '0' && c <= '9':
			end, integer := i+1, true
			for ; end < len(data) && data[end] != ',' && data[end] != ']' && data[end] != '}'; end++ {
				integer = integer && data[end] >= '0' && data[end] <= '9'
			}
			// A short integer keeps its text.
			if !integer || end-i > 18 || c == '-' {
				number, err := appendNumber(scratch[:0], string(data[i:end]))
				if err != nil {
					return 0, err
				}
				change += len(number) - (end - i)
			}
			i = end
			continue
		}
		i++
	}
	return change, nil
}
