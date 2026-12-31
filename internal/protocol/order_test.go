package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"
)

// checkOrder compares Encode with the full parse of Canonical.
func checkOrder(t *testing.T, value any) {
	t.Helper()
	data, marshalErr := json.Marshal(value, jsontext.AllowInvalidUTF8(true))
	got, err := Encode(value)
	if marshalErr != nil {
		if err == nil {
			t.Fatal("encoded an invalid value", string(got))
		}
		return
	}
	want, wantErr := Canonical(data)
	if (err == nil) != (wantErr == nil) || string(got) != string(want) {
		t.Fatalf("%q: got %q %v, want %q %v", data, got, err, want, wantErr)
	}
}

var orderSeeds = []string{
	`{}`, `[]`, `"a"`, `-0`, `1.50e3`, `18446744073709551616`, `1e400`,
	`{"b":1,"a":{"d":[{"z":1,"y":"\"}\\"}],"c":null},"":true}`,
	`{"é":1,"e":2,"\u0041":3,"\n":4,"\\":5,"\"":6,"𝄞":7,"￿":8}`,
	`{"a":"\u0000\u001f <>&","b":"\ud800","c":[false,1.0,-2,3E-7]}`,
	strings.Repeat("[", maxDepth) + strings.Repeat("]", maxDepth),
	strings.Repeat("[", maxDepth+1) + strings.Repeat("]", maxDepth+1),
}

func TestEncodeMatchesCanonical(t *testing.T) {
	for _, seed := range orderSeeds {
		checkOrder(t, jsontext.Value(seed))
	}
	checkOrder(t, struct {
		Z string         `json:"z"`
		A map[string]any `json:"a"`
		B string         `json:"b"`
	}{"last", map[string]any{"y": 1.5, "x": "bad\xffutf8", "w": []any{}}, "\x7f\u2028"})
}

func FuzzEncodeMatchesCanonical(f *testing.F) {
	for _, seed := range orderSeeds {
		f.Add(seed, "text")
	}
	f.Fuzz(func(t *testing.T, raw, text string) {
		checkOrder(t, map[string]any{"z": text, text: 1, "value": jsontext.Value(raw)})
		checkOrder(t, jsontext.Value(raw))
	})
}
