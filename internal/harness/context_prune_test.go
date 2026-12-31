package harness

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math/rand/v2"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestReadSpanPreservesJSONIdentity(t *testing.T) {
	for input, want := range map[string]string{`{}`: "", `{"offset":null}`: "null:nil", `{"offset":"1","limit":2}`: `"1":2`, `{"offset":1,"limit":2}`: "1:2", `{"limit": { "a": true }}`: `nil:{"a":true}`} {
		if got := readSpan(models.ToolCall{Arguments: jsontext.Value(input)}); got != want {
			t.Errorf("%s: got %q want %q", input, got, want)
		}
	}
}

func pruneOraclePolicy(policy PrunePolicy) map[string]any {
	return map[string]any{"keep_recent": policy.KeepRecent, "keep_recent_groups": policy.KeepRecentGroups, "min_saving_chars": policy.MinSavingChars, "pressure": policy.Pressure, "result_budget_bytes": policy.ResultBudgetBytes, "result_excerpt_bytes": policy.ResultExcerptBytes, "error_budget_bytes": policy.ErrorBudgetBytes, "error_excerpt_bytes": policy.ErrorExcerptBytes, "bash_max_chars": policy.BashMaxChars, "bash_head_chars": policy.BashHeadChars, "bash_tail_chars": policy.BashTailChars}
}

func TestPruningMatchesRust(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_PRUNE_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_PRUNE_HELPER to the Rust pruning oracle")
	}
	count := 1000
	if input := os.Getenv("SPORE_PRUNE_CASES"); input != "" {
		var err error
		count, err = strconv.Atoi(input)
		if err != nil {
			t.Fatal(err)
		}
	}
	command := exec.Command(helper)
	stdin, err := command.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := command.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	command.Stderr = os.Stderr
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		testutil.Close(t, stdin)
		testutil.Check(t, command.Process.Kill())
		// Discarded on purpose: Wait reports the kill.
		_ = command.Wait()
	}()
	reader := bufio.NewReader(stdout)
	random := rand.New(rand.NewPCG(2026, 715))
	for index := 0; index < count; index++ {
		policy := DefaultPrunePolicy()
		policy.KeepRecent = random.IntN(12)
		policy.KeepRecentGroups = random.IntN(8)
		policy.Pressure = random.IntN(2) == 0
		policy.MinSavingChars = []int{0, 32000}[random.IntN(2)]
		policy.ResultBudgetBytes = []int{1024, 4096, 65536}[random.IntN(3)]
		policy.ErrorBudgetBytes = []int{1024, 4096, 32768}[random.IntN(3)]
		if random.IntN(2) == 0 {
			policy.BashMaxChars = 256
			policy.BashHeadChars = 128
			policy.BashTailChars = 32
		}
		messages := []models.Message{models.UserMessage("task")}
		tools := []string{"bash", "read", "edit", "write", "search", "todo", "mcp"}
		outputs := []string{"unchanged repeated result ", "éç€🙂\n", "capture unavailable\n[pruned: reserved]\n", "regular output ", "\x01\tcontrol\n"}
		for group := 0; group < random.IntN(22)+1; group++ {
			if random.IntN(8) == 0 {
				messages = append(messages, models.UserMessage("next interaction"))
			}
			calls := []models.ToolCall{}
			for j := 0; j < random.IntN(3)+1; j++ {
				id := fmt.Sprintf("c%d_%d", group, j)
				name := tools[random.IntN(len(tools))]
				arguments := map[string]any{"path": []string{"a.go", "Cargo.toml", "a\npath.go", "settings.yaml"}[random.IntN(4)], "command": []string{"cat a.go", "cargo test", "export FOO=1; go test", "git status"}[random.IntN(4)]}
				if random.IntN(3) == 0 {
					arguments["offset"] = []any{nil, "1", 1}[random.IntN(3)]
				}
				calls = append(calls, models.ToolCall{ID: id, Name: name, Arguments: mustJSON(arguments)})
			}
			messages = append(messages, models.Message{Role: "assistant", ToolCalls: calls})
			for _, call := range calls {
				if random.IntN(16) == 0 {
					continue
				} // Incomplete proposals must stay intact.
				text := strings.Repeat(outputs[random.IntN(len(outputs))], random.IntN(2000)+1)
				message := models.ToolMessage(call.ID, text, random.IntN(5) == 0)
				if random.IntN(24) == 0 {
					message.ProviderData = jsontext.Value(`{"opaque":true}`)
				}
				messages = append(messages, message)
			}
		}
		data := mustJSON(map[string]any{"messages": messages, "policy": pruneOraclePolicy(policy)})
		if _, err := stdin.Write(append(data, '\n')); err != nil {
			t.Fatal(err)
		}
		line, err := reader.ReadBytes('\n')
		if err != nil {
			t.Fatal(err)
		}
		var want struct {
			Messages []models.Message `json:"messages"`
			Saved    int              `json:"saved"`
		}
		if err := json.Unmarshal(line, &want); err != nil {
			t.Fatal(err)
		}
		saved := PruneShared(messages, policy)
		if saved != want.Saved || !jsonEqual(mustJSON(messages), mustJSON(want.Messages)) {
			for i := range messages {
				if !jsonEqual(mustJSON(messages[i]), mustJSON(want.Messages[i])) {
					t.Errorf("case %d message %d got %q want %q", index, i, messages[i].Text, want.Messages[i].Text)
					break
				}
			}
			t.Fatalf("case %d savings got %d want %d policy %+v", index, saved, want.Saved, policy)
		}
	}
}
