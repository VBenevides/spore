package protocol

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
	"unicode/utf8"
)

func TestEncodedLenMatchesEncode(t *testing.T) {
	values := []any{
		jsontext.Value(`{"fraction":1e-7,"negative":-0.0,"whole":1000000.0}`),
		jsontext.Value(`[1,-1,-0,12345678901234567890,1.50,1E+2,100000000000000000000.0]`),
		jsontext.Value(`{"b":"é 𝄞 \" \\ } ] 1.0","a":[{},[],null,true,false]}`),
		map[string]any{"z": "bad \xff byte", "a": 2.5, "m": []int{1, 2, 3}},
		"\n\t\x01", 3, nil,
	}
	for _, value := range values {
		want, err := Encode(value)
		if err != nil {
			t.Fatal(value, err)
		}
		size, chars, err := EncodedLen(value)
		if err != nil || size != len(want) || chars != utf8.RuneCount(want) {
			t.Fatalf("%v: got %d %d %v, want %d %d: %s", value, size, chars, err, len(want), utf8.RuneCount(want), want)
		}
	}
}

func TestEncodedLenKeepsTheLimitsOfEncode(t *testing.T) {
	for _, depth := range []int{maxDepth - 1, maxDepth, maxDepth + 1} {
		value := jsontext.Value(strings.Repeat("[", depth) + strings.Repeat("]", depth))
		_, want := Encode(value)
		if _, _, got := EncodedLen(value); (got == nil) != (want == nil) {
			t.Fatal(depth, got, want)
		}
	}
	if _, _, err := EncodedLen(jsontext.Value(`{"n":1e999}`)); err == nil {
		t.Fatal("a number out of range was accepted")
	}
}
