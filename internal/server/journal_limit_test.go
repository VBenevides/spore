package server

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

const journalMaximum = 64 << 20

// fillJournal appends note records after the chain until the file is near target.
func fillJournal(t *testing.T, path string, target int) {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	id, length := strings.Count(string(data), "\n"), len(data)
	file, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	for length < target {
		id++
		parent := "null"
		if id > 1 {
			parent = fmt.Sprint(id - 1)
		}
		head := fmt.Sprintf(`{"version":1,"id":%d,"parent":%s,"entry":{"type":"note","text":"`, id, parent)
		room := target - length - len(head) - len("\"}}\n")
		if room < 0 {
			break
		}
		line := head + strings.Repeat("x", min(room, 1_800_000)) + "\"}}\n"
		if _, err := file.WriteString(line); err != nil {
			t.Fatal(err)
		}
		length += len(line)
	}
}

func TestTurnAtTheJournalLimitRollsOver(t *testing.T) {
	for name, tc := range map[string]struct {
		room          int
		prompt, reply string
	}{
		"prompt crosses": {1024, strings.Repeat("p", 4096), "first answer"},
		"reply crosses":  {4096, "hi", strings.Repeat("z", 8192)},
	} {
		t.Run(name, func(t *testing.T) {
			root := t.TempDir()
			path := writeJournal(t, root, "Full0001", nil)
			fillJournal(t, path, journalMaximum-tc.room)
			state := filepath.Join(root, "state")
			records := func() []string {
				t.Helper()
				live, err := harness.ReadLiveRecords(state, "Full0001")
				if err != nil {
					t.Fatal(err)
				}
				out := make([]string, len(live))
				for i, record := range live {
					out[i] = string(record)
				}
				return out
			}
			filled := len(records())
			files := func() []string {
				t.Helper()
				names, err := filepath.Glob(filepath.Join(harness.SessionsDir(state), "*.jsonl"))
				if err != nil {
					t.Fatal(err)
				}
				return names
			}
			before := files()
			script := filepath.Join(root, "script.json")
			step := fmt.Sprintf(`[{"reply":{"text":%q,"tool_calls":[],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"stop"}}]`, tc.reply)
			if err := os.WriteFile(script, []byte(step), 0o600); err != nil {
				t.Fatal(err)
			}
			config := harness.DefaultConfig()
			config.Workspace, config.StateDir, config.Backend, config.Script = root, state, "none", &script
			id := "Full0001"
			app, err := openTestApplication(config, &id)
			if err != nil {
				t.Fatal(err)
			}
			_, input, output, _ := serveApplication(t, app.(*harness.Application))
			result(t, call(t, input, output, "init", protocol.InitializeCommand{Version: 1}))
			result(t, call(t, input, output, "1", protocol.PromptCommand{Text: tc.prompt}))
			if finished := nextEvent(t, output, "turn_finished"); finished["status"] != "completed" {
				t.Fatal(finished)
			}
			info, err := os.Stat(path)
			if err != nil || info.Size() >= 1<<20 || !slices.Equal(files(), before) {
				t.Fatal(info.Size(), files(), err)
			}
			if got := result(t, call(t, input, output, "2", protocol.StateCommand{})); got["session"] != "Full0001" {
				t.Fatal(got["session"])
			}
			all := strings.Join(records(), "\n")
			// The record count stays, so prompt identities keep their meaning.
			if len(records()) < filled+2 || strings.Contains(all, `"type":"note"`) ||
				!strings.Contains(all, tc.prompt) || !strings.Contains(all, tc.reply) ||
				!strings.Contains(all, fmt.Sprintf(`"prompt_id":%d`, filled+1)) {
				t.Fatal(filled, len(records()), all[max(0, len(all)-600):])
			}
		})
	}
}
