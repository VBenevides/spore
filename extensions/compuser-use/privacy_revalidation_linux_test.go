//go:build linux

package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"os"
	"testing"
	"time"
)

func TestPrivateDirectoryRevokedModeBlocksLaterOperations(t *testing.T) {
	for _, mode := range []os.FileMode{0, 0o755, 0o770, 0o777} {
		root, directory := privateDirectory(t)
		listener, err := directory.Listen("existing.sock")
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = listener.Close() })
		t.Cleanup(func() { _ = os.Chmod(root, 0o700) })
		if err := os.Chmod(root, mode); err != nil {
			t.Fatal(err)
		}
		if connection, err := directory.Connect("existing.sock"); err == nil {
			_ = connection.Close()
			t.Fatal("connection used a directory with revoked private permissions", mode)
		}
		if created, err := directory.Listen("new.sock"); err == nil {
			_ = created.Close()
			t.Fatal("listener used a directory with revoked private permissions", mode)
		}
		now := time.Now()
		if artifact, err := directory.Retain(true, []byte("SYNTHETIC_PRIVATE_ARTIFACT"), now.Add(time.Second), now); err == nil {
			_ = artifact.Close()
			t.Fatal("artifact used a directory with revoked private permissions", mode)
		}
		if err := os.Chmod(root, 0o700); err != nil {
			t.Fatal(err)
		}
		entries, readErr := os.ReadDir(root)
		if readErr != nil || len(entries) != 1 || entries[0].Name() != "existing.sock" {
			t.Fatal("rejected operations created private files", entries, readErr)
		}
	}
}

func TestPrivateDirectoryClosedHandleRejectsNewOperations(t *testing.T) {
	_, directory := privateDirectory(t)
	if err := directory.Close(); err != nil {
		t.Fatal(err)
	}
	if listener, err := directory.Listen("closed.sock"); err == nil {
		_ = listener.Close()
		t.Fatal("closed directory created a listener")
	}
	if connection, err := directory.Connect("closed.sock"); err == nil {
		_ = connection.Close()
		t.Fatal("closed directory connected a socket")
	}
	now := time.Now()
	if artifact, err := directory.Retain(true, nil, now.Add(time.Second), now); err == nil {
		_ = artifact.Close()
		t.Fatal("closed directory retained an artifact")
	}
}

func TestAuditStallAndFullSinkDoNotBlockIndependentStageStop(t *testing.T) {
	gate, controller := stageFixture(t)
	audit, err := NewAudit(1)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	entered := make(chan struct{})
	finished := make(chan *EngineError, 1)
	go func() {
		_, err := gate.Run(ctx, MetadataEffect, func(active context.Context) (jsontext.Value, *EngineError) {
			_, err := audit.Execute("req_fixture", "win_fixture", true, func() (any, *EngineError) {
				close(entered)
				<-active.Done()
				return nil, Rejected(Cancelled)
			})
			return nil, err
		})
		finished <- err
	}()
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("synthetic audit callback did not start")
	}
	stopped := make(chan *EngineError, 1)
	go func() { stopped <- gate.Close(controller) }()
	select {
	case err := <-stopped:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("independent stop waited for the audit lock")
	}
	select {
	case err := <-finished:
		if err == nil || err.Code != Cancelled {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("cancelled audit callback did not finish")
	}
	calls := 0
	if _, err := audit.Execute("req_next", "win_fixture", true, func() (any, *EngineError) { calls++; return nil, nil }); err == nil || calls != 0 {
		t.Fatal("full audit sink allowed new work", err, calls)
	}
	if _, err := gate.Run(ctx, MetadataEffect, func(context.Context) (jsontext.Value, *EngineError) { calls++; return nil, nil }); err == nil || calls != 0 {
		t.Fatal("stopped gate allowed new work", err, calls)
	}
	records := audit.Drain()
	if len(records) != 1 || records[0].Status == nil || *records[0].Status != Cancelled || audit.Counters().CancelledTotal != 1 {
		t.Fatal(records)
	}
}
