package computeruse

import (
	"bytes"
	"encoding/binary"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func frameBytes(b []byte) []byte {
	var h [4]byte
	binary.BigEndian.PutUint32(h[:], uint32(len(b)))
	return append(h[:], b...)
}
func TestWireRequestsAndBoundaries(t *testing.T) {
	args := jsontext.Value(executeFixture(fixtureActions()[0]))
	call := RPCRequest{JSONRPC: "2.0", ID: "rpc_fixture", Method: ToolExecute, Params: Parameters{SchemaVersion: "1.0", Arguments: args}}
	request, e := ReadRequest(bytes.NewReader(frameBytes(encoded(t, call))))
	if e != nil {
		t.Fatal(e)
	}
	now := time.Now()
	c := new(counter)
	reply, e := InvokeRPC(c, request, now, now)
	if e != nil || c.calls != 1 || string(reply.Result) != `"accepted"` {
		t.Fatal(reply, e, c)
	}
	for _, b := range [][]byte{nil, make([]byte, 4), {0, 16, 0, 1}, frameBytes([]byte("{")), {0, 0, 0, 2, '{'}, frameBytes([]byte("[]")), frameBytes([]byte(`{"jsonrpc":"2.0","id":"rpc","id":"duplicate"}`))} {
		if _, e := ReadRequest(bytes.NewReader(b)); e == nil {
			t.Fatal("accepted", b)
		}
	}
	for _, test := range []struct{ version, id, rpc string }{{"2.0", "rpc", "2.0"}, {"1.0", "", "2.0"}, {"1.0", "rpc", "1.0"}} {
		call.Params.SchemaVersion = test.version
		call.ID = test.id
		call.JSONRPC = test.rpc
		c := new(counter)
		reply, e := InvokeRPC(c, call, now, now)
		if c.calls != 0 || e == nil && reply.Error == nil {
			t.Fatal(test, e)
		}
	}
}

type brokenWriter struct{}

func (brokenWriter) Write([]byte) (int, error) { return 0, io.ErrClosedPipe }
func TestReplyFailureHasUnknownDispatch(t *testing.T) {
	var output bytes.Buffer
	reply := RPCReply{JSONRPC: "2.0", ID: "rpc_fixture", Result: encoded(t, map[string]string{"payload": strings.Repeat("x", MaxFrameBytes)})}
	e := WriteReply(&output, reply)
	if e == nil || e.Dispatched != DispatchUnknown || *e.RequestID != "rpc_fixture" || output.Len() != 0 {
		t.Fatal(e, output.Len())
	}
	reply.Result = jsontext.Value(`{"ok":true}`)
	if e := WriteReply(brokenWriter{}, reply); e == nil || e.Dispatched != DispatchUnknown {
		t.Fatal(e)
	}
	if e := WriteReply(&output, reply); e != nil {
		t.Fatal(e)
	}
	if int(binary.BigEndian.Uint32(output.Bytes()[:4])) != output.Len()-4 {
		t.Fatal(output.Len())
	}
}
func TestErrorsRoundTripWithoutEcho(t *testing.T) {
	for _, code := range []ErrorCode{PermissionDenied, ApprovalRequired, Unsupported, BackgroundUnavailable, TargetNotFound, StaleSnapshot, StaleFrame, TargetChanged, InputBusy, UserIntervened, Timeout, OutcomeUnknown, Cancelled, Internal, InvalidRequest, IncompatibleVersion} {
		for _, dispatch := range []Dispatched{NotDispatched, WasDispatched, DispatchUnknown} {
			e := Rejected(code)
			e.Dispatched = dispatch
			var decoded EngineError
			if protocol.Decode(encoded(t, e), &decoded) != nil || !reflect.DeepEqual(e, &decoded) {
				t.Fatal(e, decoded)
			}
		}
	}
	raw := executeFixture(`{"type":"PRIVATE_SECRET"}`)
	_, e := callFixture(ToolExecute, raw, "1.0", 0)
	if e == nil || strings.Contains(string(encoded(t, e)), "PRIVATE_SECRET") {
		t.Fatal(e)
	}
	e = UnknownOutcome("req_fixture", 1)
	var decoded EngineError
	if err := json.Unmarshal(encoded(t, e), &decoded); err != nil || !reflect.DeepEqual(e, &decoded) {
		t.Fatal(e, decoded)
	}
}
func TestSchemasAreStrictAndDetached(t *testing.T) {
	for _, tool := range []Tool{ToolSession, ToolObserve, ToolExecute} {
		b, e := InputSchema(tool)
		if e != nil || !b.IsValid() {
			t.Fatal(tool, e)
		}
		var schema map[string]jsontext.Value
		_ = json.Unmarshal(b, &schema)
		if string(schema["x-schema-version"]) != `"1.0"` {
			t.Fatal(tool)
		}
		b[0] = 'x'
		again, _ := InputSchema(tool)
		if !again.IsValid() {
			t.Fatal("schema shares mutable storage")
		}
	}
}
func TestValidatedRequestIsDetached(t *testing.T) {
	r, e := Parse(ToolExecute, []byte(executeFixture(fixtureActions()[0])))
	if e != nil {
		t.Fatal(e)
	}
	now := time.Now()
	call, e := Validate(r, "1.0", now, now)
	if e != nil {
		t.Fatal(e)
	}
	b := call.Request().Arguments()
	for i := range b {
		b[i] = 'x'
	}
	if !call.Request().Arguments().IsValid() {
		t.Fatal("validated bytes changed")
	}
	if _, e := Validate(Request{}, "1.0", now, now); e == nil {
		t.Fatal("zero request accepted")
	}
}
