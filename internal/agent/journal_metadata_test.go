package agent

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
)

// referenceRecordKind retains the original raw-map behavior for differential
// tests. Both paths must reject invalid JSON, not just find a type prefix.
func referenceRecordKind(record jsontext.Value) string {
	if fields := archivedFields(record); fields != nil {
		return archivedName(fields, 1, "message", "tool_outcome")
	}
	kind, _ := stringOf(members(record)["type"])
	return kind
}

func metadataSeeds() []string {
	return []string{
		`{"type":"message","message":{"role":"assistant","text":"hello"}}`,
		`{"message":{"text":"hello"},"type":"tool_outcome"}`,
		`{"type":"continuation","text":"continue"}`,
		`{"ty\u0070e":"message"}`,
		`{"Type":"message"}`, `{"type":null}`, `{"type":42}`, `{"type":true}`,
		`{"type":[]}`, `{"type":{}}`, `{"message":{"type":"message"}}`,
		`{"type":"message","type":"steering"}`,
		`{"type":"message","message":{"text":"one","text":"two"}}`,
		`{"type":"message","message":{"text":"unterminated}}`,
		`{"type":"message"} trailing`, `{"type":"message"}{}`,
		`{"type":"message","body":[1,]}`, `{"type":"message","body":NaN}`,
		"{\"type\":\"message\",\"text\":\"\xff\"}",
		`[-641204,0,1]`, `[-641204,1,2]`, `[-641204,999,0]`,
		`null`, `[]`, `"message"`, ``,
		`{"type":"message","message":{"text":"` + strings.Repeat(`private é\n`, 4096) + `"}}`,
	}
}

func TestRecordKindMetadataMatchesOriginalValidation(t *testing.T) {
	for _, seed := range metadataSeeds() {
		record := jsontext.Value(seed)
		if got, want := RecordKind(record), referenceRecordKind(record); got != want {
			t.Errorf("record %.100q: kind %q, want %q", seed, got, want)
		}
	}
}

func FuzzRecordKindMetadata(f *testing.F) {
	for _, seed := range metadataSeeds() {
		f.Add(seed)
	}
	f.Fuzz(func(t *testing.T, data string) {
		if len(data) > 64<<10 {
			t.Skip()
		}
		record := jsontext.Value(data)
		if got, want := RecordKind(record), referenceRecordKind(record); got != want {
			t.Errorf("record %.100q: kind %q, want %q", data, got, want)
		}
	})
}

func BenchmarkJournalRecordKind(b *testing.B) {
	record := jsontext.Value(`{"type":"message","message":{"role":"assistant","text":"` + strings.Repeat(`alpha é\n`, 2048) + `"}}`)
	for _, test := range []struct {
		name string
		read func(jsontext.Value) string
	}{{"Original", referenceRecordKind}, {"Metadata", RecordKind}} {
		b.Run(test.name, func(b *testing.B) {
			b.ReportAllocs()
			b.SetBytes(int64(len(record)))
			for b.Loop() {
				if got := test.read(record); got != "message" {
					b.Fatal(got)
				}
			}
		})
	}
}
