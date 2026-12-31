package harness

import (
	"encoding/json/jsontext"
	"strings"
	"sync"
	"testing"
)

func legacyRecordHeader(record jsontext.Value) recordHeader {
	kind, _ := valueString(member(record, "type"))
	role, ok := valueString(member(member(record, "message"), "role"))
	if !ok {
		role, _ = valueString(member(record, "role"))
	}
	return recordHeader{kind, role}
}

func TestRecordHeaderPreservesValidationAndRoleRules(t *testing.T) {
	for _, source := range []string{
		`{}`, `[]`, `null`, `{"type":"message"}`, `{"type":"message","message":{"role":"user"}}`,
		`{"type":"message","message":{"role":""},"role":"user"}`,
		`{"type":"message","message":{"role":null},"role":"assistant"}`,
		`{"type":"message","message":null,"role":"tool"}`,
		`{"type":7,"role":"user"}`, `{"type":"message","message":{"role":"界"}}`,
		`{"type":"message","message":{"role":"user","text":"x","text":"y"}}`,
		`{"type":"message","type":"usage"}`, `{"type":"message","payload":{"x":1,"x":2}}`,
		`{"type":"message","payload":[1,]}`, `{"type":"message"} null`,
		`{"type":"message","message":{"role":"user","payload":[{"unknown":"\u0061"}]}}`,
	} {
		t.Run(source, func(t *testing.T) {
			record := jsontext.Value(source)
			if got, want := readRecordHeader(record), legacyRecordHeader(record); got != want {
				t.Fatalf("got %+v want %+v", got, want)
			}
		})
	}
}

func TestRecordHeaderLongTextAndPoolReuse(t *testing.T) {
	first := mustJSON(map[string]any{"type": "message", "message": map[string]any{"role": "assistant", "text": strings.Repeat("界 escaped\n", 20000)}})
	if got := readRecordHeader(first); got != (recordHeader{"message", "assistant"}) {
		t.Fatal(got)
	}
	for index := range first {
		first[index] = 'x'
	}
	for range 100 {
		got := readRecordHeader(jsontext.Value(`{"type":"usage"}`))
		if got != (recordHeader{"usage", ""}) {
			t.Fatal("stale decoder state", got)
		}
	}
}

func TestRecordHeaderConcurrentFirstUse(t *testing.T) {
	var workers sync.WaitGroup
	for range 16 {
		workers.Go(func() {
			for range 100 {
				got := readRecordHeader(jsontext.Value(`{"message":{"role":"user"},"type":"message"}`))
				if got != (recordHeader{"message", "user"}) {
					t.Error(got)
				}
			}
		})
	}
	workers.Wait()
}

func FuzzRecordHeaderMatchesValidatedMemberLookup(f *testing.F) {
	for _, source := range []string{`{}`, `{"type":"message","message":{"role":"user"}}`, `{"type":"usage","role":"tool"}`} {
		f.Add([]byte(source))
	}
	f.Fuzz(func(t *testing.T, source []byte) {
		if got, want := readRecordHeader(source), legacyRecordHeader(source); got != want {
			t.Fatalf("got %+v want %+v", got, want)
		}
	})
}
