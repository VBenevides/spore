//go:build linux

package computeruse

import (
	"context"
	"encoding/binary"
	"encoding/json/v2"
	"io"
	"net"
	"os"
	"testing"
	"time"
)

func ipcSessionFixture(t *testing.T, owner uint32) *SessionWorker {
	t.Helper()
	worker, _, err := NewSessionWorker(t.Context(), owner, true, BackendReport{ID: "private", Kind: SwayBackend})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = worker.Close() })
	return worker
}

func sessionConnection(t *testing.T, worker *SessionWorker) (*net.UnixConn, <-chan *EngineError) {
	t.Helper()
	_, directory := privateDirectory(t)
	listener, err := directory.Listen("session.sock")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = listener.Close() })
	client, err := directory.Connect("session.sock")
	if err != nil {
		t.Fatal(err)
	}
	server, err := listener.Accept()
	if err != nil {
		_ = client.Close()
		t.Fatal(err)
	}
	finished := make(chan *EngineError, 1)
	go func() { finished <- worker.ServeConnection(server); close(finished) }()
	t.Cleanup(func() {
		_ = client.Close()
		_ = worker.Close()
		select {
		case err, ok := <-finished:
			if ok && err != nil {
				t.Error("unconsumed metadata connection failure", err)
			}
		case <-time.After(5 * time.Second):
			t.Error("owned metadata connection did not stop")
		}
	})
	return client, finished
}

func sendSessionRequest(t *testing.T, client *net.UnixConn, id, operation string) {
	t.Helper()
	raw, marshalErr := json.Marshal(SessionControl{Operation: operation, SessionID: id})
	if marshalErr != nil {
		t.Fatal(marshalErr)
	}
	request := RPCRequest{JSONRPC: "2.0", ID: "req_fixture", Method: ToolSession, Params: Parameters{SchemaVersion: SchemaVersion, Arguments: raw}}
	body, marshalErr := json.Marshal(request)
	if marshalErr != nil {
		t.Fatal(marshalErr)
	}
	var header [4]byte
	binary.BigEndian.PutUint32(header[:], uint32(len(body)))
	if err := writeAll(client, header[:]); err != nil {
		t.Fatal(err)
	}
	if err := writeAll(client, body); err != nil {
		t.Fatal(err)
	}
}

func receiveSessionReply(t *testing.T, client *net.UnixConn) RPCReply {
	t.Helper()
	if err := client.SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	var header [4]byte
	if _, err := io.ReadFull(client, header[:]); err != nil {
		t.Fatal(err)
	}
	length := binary.BigEndian.Uint32(header[:])
	if length == 0 || length > MaxFrameBytes {
		t.Fatal("invalid reply frame length", length)
	}
	body := make([]byte, length)
	if _, err := io.ReadFull(client, body); err != nil {
		t.Fatal(err)
	}
	var reply RPCReply
	if err := json.Unmarshal(body, &reply); err != nil {
		t.Fatal(err)
	}
	return reply
}

func TestSessionIPCMetadataCallsReuseOneOwnedSession(t *testing.T) {
	worker := ipcSessionFixture(t, uint32(os.Geteuid()))
	client, finished := sessionConnection(t, worker)
	id := worker.Status().Session.ID
	for range 2 {
		sendSessionRequest(t, client, id, "status")
		reply := receiveSessionReply(t, client)
		var status SessionStatus
		if reply.Error != nil || json.Unmarshal(reply.Result, &status) != nil || status.Session.ID != id || status.LastObservationID != nil || status.Session.Access != ReadOnly {
			t.Fatal(reply.Error)
		}
	}
	sendSessionRequest(t, client, id, "close")
	reply := receiveSessionReply(t, client)
	var status SessionStatus
	if reply.Error != nil || json.Unmarshal(reply.Result, &status) != nil || status.Session.State != Closed {
		t.Fatal(reply.Error)
	}
	select {
	case err := <-finished:
		if err == nil || err.Code != Cancelled {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("closed metadata connection survived")
	}
}

func TestSessionIPCKernelPeerOwnerMustMatchWorker(t *testing.T) {
	worker := ipcSessionFixture(t, uint32(os.Geteuid())+1)
	_, finished := sessionConnection(t, worker)
	select {
	case err := <-finished:
		if err == nil || err.Code != PermissionDenied || err.Dispatched != NotDispatched {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("foreign session owner was not refused")
	}
}

func TestSessionIPCE6FailedReplyInvalidatesWithoutReplay(t *testing.T) {
	worker := ipcSessionFixture(t, uint32(os.Geteuid()))
	client, finished := sessionConnection(t, worker)
	if err := client.CloseRead(); err != nil {
		t.Fatal(err)
	}
	sendSessionRequest(t, client, worker.Status().Session.ID, "status")
	select {
	case err := <-finished:
		if err == nil || err.Code != OutcomeUnknown || err.Dispatched != DispatchUnknown {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("failed reply did not end the exchange")
	}
	if worker.Status().Session.State != Failed || worker.Context().Err() == nil {
		t.Fatal("failed exchange restored a live session")
	}
}

func TestSessionIPCParentCancellationInterruptsPendingRead(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	worker, _, err := NewSessionWorker(ctx, uint32(os.Geteuid()), true, BackendReport{ID: "private", Kind: SwayBackend})
	if err != nil {
		t.Fatal(err)
	}
	_, finished := sessionConnection(t, worker)
	cancel()
	select {
	case err := <-finished:
		if err == nil || err.Code != Cancelled {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("cancelled session retained a pending read")
	}
	if worker.Status().Session.State != Closed {
		t.Fatal("cancelled session remained open")
	}
}
