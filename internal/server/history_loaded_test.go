package server

import (
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/testutil"
)

// The first history read after a resume uses the records of the open session,
// and a read of another session does not.
func TestServerHistoryUsesTheLoadedJournal(t *testing.T) {
	root := t.TempDir()
	writeJournal(t, root, "Held0001", []string{"HELD-MARKER prompt"})
	writeJournal(t, root, "Away0001", []string{"AWAY-MARKER prompt"})
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, root+"/state", "none"
	id := "Held0001"
	app, err := harness.OpenApplication(config, "", &id)
	if err != nil {
		t.Fatal(err)
	}
	server := NewServer(app)
	defer testutil.Close(t, app)
	state := app.Config().StateDir
	if journal, ok := server.history.Loaded(harness.SessionPath(state, id)); !ok || len(journal.Records) == 0 {
		t.Fatal("the resumed journal is not handed over", ok, len(journal.Records))
	}
	if _, ok := server.history.Loaded(harness.SessionPath(state, "Away0001")); ok {
		t.Fatal("another journal was handed over")
	}
}
