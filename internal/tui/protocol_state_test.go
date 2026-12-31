package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"math"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestClientProtocolInitialization(t *testing.T) {
	for _, raw := range []string{`{"state":{},"version":null}`, `{"state":{},"version":"1"}`, `{"state":{}}`, `{"state":{},"version":-1}`, `{"state":{},"version":1.1}`, `{"state":{},"version":2}`, `{"state":null,"version":1}`} {
		var state ClientProtocol
		if state.AcceptResult(jsontext.Value(raw)) == nil || state.Ready {
			t.Fatal(raw, state)
		}
	}
	var state ClientProtocol
	if e := state.AcceptResult(jsontext.Value(`{"state":{"session":"s","n":18446744073709551615},"version":1,"capabilities":["a",1,null,"b","a"]}`)); e != nil {
		t.Fatal(e)
	}
	if !state.Ready || !state.Supports("a") || !state.Supports("b") || state.Supports("c") {
		t.Fatal(state)
	}
	if string(state.Snapshot["n"]) != "18446744073709551615" {
		t.Fatal(state.Snapshot)
	}
	if e := state.AcceptResult(jsontext.Value(`{"session":"side","accepted":true}`)); e != nil {
		t.Fatal(e)
	}
	if string(state.Snapshot["session"]) != `"s"` {
		t.Fatal("side acknowledgement overwrote main snapshot")
	}
	if e := state.AcceptResult(jsontext.Value(`{"session":"next"}`)); e != nil {
		t.Fatal(e)
	}
	if string(state.Snapshot["session"]) != `"next"` {
		t.Fatal(state.Snapshot)
	}
	// Ordinary snapshot replies after initialization need no version field.
	if e := state.AcceptResult(jsontext.Value(`{"state":{"session":"third"}}`)); e != nil {
		t.Fatal(e)
	}
}
func TestClientProtocolEventsAndRestart(t *testing.T) {
	var state ClientProtocol
	apply := func(seq uint64, kind protocol.EventKind, want bool) {
		t.Helper()
		ok, e := state.AcceptEvent(protocol.Event{Sequence: seq, Kind: kind})
		if ok != want || e != nil {
			t.Fatal(seq, ok, e)
		}
	}
	apply(1, protocol.NoticeEvent{}, true)
	apply(1, protocol.NoticeEvent{}, false)
	if _, e := state.AcceptEvent(protocol.Event{Sequence: 3, Kind: protocol.NoticeEvent{}}); e == nil || !strings.Contains(e.Error(), "sequence gap") {
		t.Fatal(e)
	}
	var snapshot protocol.StateSnapshot
	if e := json.Unmarshal([]byte(`{"session":"changed","unknown":9007199254740993}`), &snapshot); e != nil {
		t.Fatal(e)
	}
	apply(2, protocol.StateEvent{Snapshot: snapshot}, true)
	if string(state.Snapshot["unknown"]) != "9007199254740993" {
		t.Fatal(state.Snapshot)
	}
	state.Ready = true
	apply(3, protocol.RestartingEvent{}, true)
	if state.Ready {
		t.Fatal("restart did not clear readiness")
	}
	apply(1, protocol.RestartedEvent{}, true)
	if !state.Reinitialize {
		t.Fatal("missing reinitialize request")
	}
	state.sequence = math.MaxUint64
	apply(math.MaxUint64, protocol.NoticeEvent{}, false)
}
func TestActivity(t *testing.T) {
	var a Activity
	now := time.Now()
	a.Sample(time.Hour, now)
	a.Finish(now)
	if a.Started() || a.Elapsed(now) != 0 {
		t.Fatal(a)
	}
	a.Start(now)
	if !a.Started() {
		t.Fatal(a)
	}
	if a.Elapsed(now.Add(-time.Second)) != 0 {
		t.Fatal("negative elapsed")
	}
	a.Sample(5*time.Second, now.Add(time.Second))
	if a.Elapsed(now.Add(2*time.Second)) != 6*time.Second {
		t.Fatal(a)
	}
	a.Sample(time.Second, now.Add(3*time.Second))
	if a.Elapsed(now.Add(4*time.Second)) != 8*time.Second {
		t.Fatal(a)
	}
	a.Finish(now.Add(5 * time.Second))
	if a.Elapsed(now.Add(time.Hour)) != 9*time.Second {
		t.Fatal(a)
	}
	a.Start(now)
	if a.Elapsed(now) != 0 {
		t.Fatal(a)
	}
	a.Sample(time.Duration(math.MaxInt64), now)
	if a.Elapsed(now.Add(time.Second)) != time.Duration(math.MaxInt64) {
		t.Fatal("duration overflow")
	}
}
