package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestCommandOutputPersistenceAndPageOwnership(t *testing.T) {
	root := t.TempDir()
	var s ClientState
	now := time.Now()
	raw, _ := json.Marshal(map[string]any{"version": 1, "state": map[string]any{"session": "SessionAAA", "state_dir": root, "page_count": 1, "page": map[string]any{"index": 0, "prompt_id": 1, "archived": false}}})
	if e := s.AcceptResult(jsontext.Value(raw), now); e != nil {
		t.Fatal(e)
	}
	s.Submitted("prompt", nil)
	s.CommandSource = "/stats   value"
	s.RecordCommandOutput("report\x1b[31m")
	path := filepath.Join(root, "sessions", "SessionAAA", "command-output.json")
	bytes, ok, e := ReadPrivateBytes(path, MaxCommandOutputBytes)
	if e != nil || !ok {
		t.Fatal("output file", ok, e)
	}
	var disk map[string]jsontext.Value
	if e := json.Unmarshal(bytes, &disk); e != nil {
		t.Fatal(e)
	}
	blocks := jsonArray(disk["blocks"])
	if len(blocks) != 1 {
		t.Fatal("blocks", len(blocks))
	}
	entry := jsonObject(blocks[0])
	if stringValue(entry["command"]) != "/stats value" || stringValue(entry["text"]) != "report[31m" {
		t.Fatal(entry)
	}
	if entry["page"].Kind() != 'n' {
		t.Fatal("live output bound before a saved page", string(entry["page"]))
	}
	var reloaded ClientState
	if e := reloaded.AcceptResult(jsontext.Value(raw), time.Unix(1, 0)); e != nil {
		t.Fatal(e)
	}
	reloaded.Submissions = s.Submissions
	reloaded.LoadCommandOutput()
	if len(reloaded.CommandOutput) != 1 || reloaded.CommandOutput[0].Text != "report[31m" || reloaded.CommandOutput[0].Command == nil || *reloaded.CommandOutput[0].Command != "/stats value" {
		t.Fatal("reload", reloaded.CommandOutput)
	}
	// Page save adopts live command output with the saved page identity.
	reloaded.Submissions = s.Submissions
	reloaded.Pages = nil
	testutil.Check(t, reloaded.LoadPage(jsontext.Value(`{"index":0,"offset":0,"total":1,"text":"answer"}`), true, nil))
	reloaded.Pages.FollowLatest = true
	reloaded.Submissions = s.Submissions
	reloaded.CommandOutput[0].Submission = s.Submissions
	reloaded.AttachLiveCommands()
	reloaded.LoadCommandOutput()
	if len(reloaded.CommandOutput) != 1 || reloaded.CommandOutput[0].Page == nil || reloaded.CommandOutput[0].Page.Index != 0 {
		t.Fatal("attach", reloaded.CommandOutput)
	}
	// A submission advances live blocks so they stay in the earlier transcript.
	var live ClientState
	live.Snapshot = map[string]jsontext.Value{}
	rawLive, _ := json.Marshal(map[string]any{"state_dir": root, "session": "SessionAAA"})
	_ = json.Unmarshal(rawLive, &live.Snapshot)
	live.Submissions = 1
	live.CommandOutput = []SavedCommandBlock{{Text: "local", Submission: 1}}
	live.AdvanceLiveCommands()
	if live.CommandOutput[0].Submission != 2 {
		t.Fatal("advance", live.CommandOutput[0].Submission)
	}
	// Over many saved blocks, the oldest blocks are dropped.
	var many ClientState
	many.Snapshot = map[string]jsontext.Value{}
	rawState, _ := json.Marshal(map[string]any{"state_dir": root, "session": "SessionAAA"})
	_ = json.Unmarshal(rawState, &many.Snapshot)
	many.CommandOutput = make([]SavedCommandBlock, MaxCommandOutputBlocks+30)
	for i := range many.CommandOutput {
		many.CommandOutput[i] = SavedCommandBlock{Text: strings.Repeat("x", 100), After: i}
	}
	many.saveCommandOutput()
	if len(many.CommandOutput) > MaxCommandOutputBlocks {
		t.Fatal("save bound", len(many.CommandOutput))
	}
}
