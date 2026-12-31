package computeruse

import (
	"bytes"
	"encoding/binary"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

type Parameters struct {
	protocol.Closed
	SchemaVersion string         `json:"schema_version"`
	Arguments     jsontext.Value `json:"arguments"`
}
type RPCRequest struct {
	protocol.Closed
	JSONRPC string     `json:"jsonrpc"`
	ID      string     `json:"id"`
	Method  Tool       `json:"method"`
	Params  Parameters `json:"params"`
}
type RPCError struct {
	protocol.Closed
	Code    int32        `json:"code"`
	Message string       `json:"message"`
	Data    *EngineError `json:"data"`
}
type RPCReply struct {
	JSONRPC string         `json:"jsonrpc"`
	ID      string         `json:"id"`
	Result  jsontext.Value `json:"result,omitempty"`
	Error   *RPCError      `json:"error,omitempty"`
}

// ReadRequest reads the daemon's bounded big-endian framing, not MCP framing.
// Duplicate members anywhere are refused before backend access.
func ReadRequest(reader io.Reader) (RPCRequest, *EngineError) {
	var header [4]byte
	bad := func() (RPCRequest, *EngineError) { return RPCRequest{}, Rejected(InvalidRequest) }
	if _, e := io.ReadFull(reader, header[:]); e != nil {
		return bad()
	}
	n := binary.BigEndian.Uint32(header[:])
	if n == 0 || n > MaxFrameBytes {
		return bad()
	}
	payload := make([]byte, n)
	if _, e := io.ReadFull(reader, payload); e != nil {
		return bad()
	}
	var request RPCRequest
	if protocol.Decode(payload, &request) != nil || request.Method != ToolSession && request.Method != ToolObserve && request.Method != ToolExecute {
		return bad()
	}
	return request, nil
}

// InvokeRPC validates before backend access. The socket layer authenticates peers.
func InvokeRPC(backend Backend, call RPCRequest, received, now time.Time) (RPCReply, *EngineError) {
	if !validID(call.ID) || call.JSONRPC != "2.0" {
		return RPCReply{}, Rejected(InvalidRequest)
	}
	value, err := InvokeJSON(backend, call.Method, call.Params.Arguments, call.Params.SchemaVersion, received, now)
	reply := RPCReply{JSONRPC: "2.0", ID: call.ID, Result: value}
	if err != nil {
		copy := *err
		if copy.RequestID == nil {
			id := call.ID
			copy.RequestID = &id
		}
		code := int32(-32000)
		if copy.Code == InvalidRequest || copy.Code == IncompatibleVersion {
			code = -32602
		}
		reply.Result = nil
		reply.Error = &RPCError{Code: code, Message: "Computer Use request failed.", Data: &copy}
	}
	return reply, nil
}

type boundedBuffer struct{ bytes.Buffer }

func (b *boundedBuffer) Write(p []byte) (int, error) {
	if len(p) > MaxFrameBytes-b.Len() {
		return 0, io.ErrShortBuffer
	}
	return b.Buffer.Write(p)
}

// WriteReply never claims that a failed write proves no input was dispatched.
func WriteReply(writer io.Writer, reply RPCReply) *EngineError {
	unknown := func() *EngineError {
		e := Rejected(OutcomeUnknown)
		e.Dispatched = DispatchUnknown
		e.Message = "The reply could not be delivered."
		e.Recovery = "Observe the target before another attempt. Do not replay input automatically."
		id := reply.ID
		if reply.Error != nil && reply.Error.Data != nil && reply.Error.Data.RequestID != nil {
			id = *reply.Error.Data.RequestID
		}
		e.RequestID = &id
		return e
	}
	buffer := new(boundedBuffer)
	if json.MarshalWrite(buffer, reply) != nil {
		return unknown()
	}
	var header [4]byte
	binary.BigEndian.PutUint32(header[:], uint32(buffer.Len()))
	if e := writeAll(writer, header[:]); e != nil {
		return unknown()
	}
	if e := writeAll(writer, buffer.Bytes()); e != nil {
		return unknown()
	}
	return nil
}
func writeAll(writer io.Writer, b []byte) error {
	for len(b) > 0 {
		n, e := writer.Write(b)
		if n < 0 || n > len(b) {
			return io.ErrShortWrite
		}
		b = b[n:]
		if e != nil {
			return e
		}
		if n == 0 {
			return io.ErrShortWrite
		}
	}
	return nil
}
