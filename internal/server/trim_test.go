package server

import (
	"testing"
	"time"
)

func TestHistoryReadsTrimOncePerWindowWhenIdle(t *testing.T) {
	server := &Server{started: time.Now()}
	server.running = true
	if server.trimAfterRead() {
		t.Fatal("trimmed during a turn")
	}
	server.running, server.compacting = false, true
	if server.trimAfterRead() {
		t.Fatal("trimmed during a compaction")
	}
	server.compacting = false
	if !server.trimAfterRead() {
		t.Fatal("the first idle read did not trim")
	}
	for range 9 {
		if server.trimAfterRead() {
			t.Fatal("trimmed twice in one window")
		}
	}
}
