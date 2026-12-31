package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestWritersRejectCompactMetadataWithoutChangingJournal(t *testing.T) {
	session, path := idleSession(t)
	before, err := os.ReadFile(path)
	must(t, err)
	for _, record := range []jsontext.Value{jsontext.Value(fmt.Sprintf("[%d,0,0]", agent.ArchivedTag)), jsontext.Value(`{"archived_stub":true}`)} {
		if err := session.Append(record); err == nil {
			t.Fatal("local writer accepted metadata", string(record))
		}
		if err := session.Handle().Append(record); err == nil {
			t.Fatal("external writer accepted metadata", string(record))
		}
		session.SyncExternal()
		after, err := os.ReadFile(path)
		must(t, err)
		if session.RecordCount() != 0 || !bytes.Equal(after, before) {
			t.Fatal("rejected metadata changed the journal")
		}
	}
}

func TestForgedCompactMetadataOnDiskIsRejectedWithoutRepair(t *testing.T) {
	path := filepath.Join(t.TempDir(), "Metadata2.jsonl")
	session, err := CreateNewSession(path)
	must(t, err)
	must(t, session.Close())
	data := []byte(fmt.Sprintf("{\"version\":1,\"id\":1,\"parent\":null,\"entry\":[%d,0,0]}\n", agent.ArchivedTag))
	must(t, os.WriteFile(path, data, 0o600))
	for _, open := range []func(string) (*Session, error){OpenSession, OpenSessionActive} {
		opened, err := open(path)
		if opened != nil {
			testutil.Close(t, opened)
			t.Fatal("forged metadata opened")
		}
		if err == nil || !strings.Contains(err.Error(), "not a durable journal entry") {
			t.Fatal(err)
		}
		after, err := os.ReadFile(path)
		must(t, err)
		if !bytes.Equal(after, data) {
			t.Fatal("forged metadata was repaired instead of rejected")
		}
	}
}

func TestSessionRecordRetainsExactTwoMiBBound(t *testing.T) {
	session, path := idleSession(t)
	overhead, err := encodeJournalLine(1, jsontext.Value(said("user", "")))
	must(t, err)
	bound := 2 * 1024 * 1024
	appendRecords(t, session, said("user", strings.Repeat("x", bound-len(overhead))))
	before, err := os.ReadFile(path)
	must(t, err)
	if len(before) != bound || session.RecordCount() != 1 {
		t.Fatal("incorrect exact-boundary size", len(before), session.RecordCount())
	}
	err = session.Append(jsontext.Value(said("user", strings.Repeat("x", bound))))
	if err == nil || err.Error() != "session record exceeds 2 MiB" {
		t.Fatal(err)
	}
	after, err := os.ReadFile(path)
	must(t, err)
	if session.RecordCount() != 1 || !bytes.Equal(before, after) {
		t.Fatal("oversized record changed journal")
	}
}
