package agent

import (
	"encoding/json/jsontext"
	"strconv"
	"testing"
)

func TestReadHeader(t *testing.T) {
	for record, want := range map[string]Header{
		`{"type":"message","message":{"role":"user","text":"x"}}`: {Kind: "message", Role: "user"},
		`{"role":"tool","type":"usage"}`:                          {Kind: "usage", Role: "tool"},
		`{"type":"message","archived_stub":true}`:                 {Kind: "message", Stub: true},
		`{"type":"message","archived_stub":false}`:                {Kind: "message"},
		`{"type":"a","type":"b"}`:                                 {},
		`{"type":"a","x":{"y":1,"y":2}}`:                          {},
		`{"type":"a"} x`:                                          {},
		`[1]`:                                                     {},
	} {
		for range 2 { // the second read is cached
			if got := ReadHeader(jsontext.Value(record)); got != want {
				t.Fatal(record, got, want)
			}
		}
	}
}

// A record that changes in place gets its new header.
func TestReadHeaderFollowsAChangedRecord(t *testing.T) {
	record := jsontext.Value(`{"type":"message","message":{"role":"user"}}`)
	ReadHeader(record)
	copy(record, `{"type":"message","message":{"role":"tool"}}`)
	if got := ReadHeader(record); got.Role != "tool" {
		t.Fatal(got)
	}
}

func TestHeaderCacheIsBounded(t *testing.T) {
	for i := range headerKinds + 10 {
		kind := "kind-" + strconv.Itoa(i)
		if got := ReadHeader(jsontext.Value(`{"type":"` + kind + `"}`)); got.Kind != kind {
			t.Fatal(got)
		}
	}
	headers.RLock()
	defer headers.RUnlock()
	if len(headers.distinct) > headerKinds || len(headers.ids) > headerEntries {
		t.Fatal(len(headers.distinct), len(headers.ids))
	}
}
