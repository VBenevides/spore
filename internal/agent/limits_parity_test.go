package agent

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func assertUsageAttempts(t *testing.T, h *harness, attempts int) {
	t.Helper()
	usage := 0
	for _, record := range h.store.records {
		var row struct {
			Type  string       `json:"type"`
			Usage models.Usage `json:"usage"`
		}
		if err := json.Unmarshal(record, &row); err != nil {
			t.Fatal(err)
		}
		if row.Type == "usage" {
			usage++
			if row.Usage.OutputTokens != 1 {
				t.Error(row.Usage)
			}
		}
	}
	if usage != attempts || count[protocol.UsageEvent](h.events) != attempts {
		t.Error("usage attempts", usage, count[protocol.UsageEvent](h.events), "want", attempts)
	}
}

func TestToolCallGroupsAboveSixteen(t *testing.T) {
	for _, size := range []int{16, 17, 64} {
		var mu sync.Mutex
		var completed []int
		tool := &testTool{name: "count", parallel: true, run: func(_ context.Context, arguments string) (string, error) {
			var params struct {
				Index int `json:"index"`
			}
			if err := json.Unmarshal([]byte(arguments), &params); err != nil {
				return "", err
			}
			mu.Lock()
			completed = append(completed, params.Index)
			mu.Unlock()
			return fmt.Sprint(params.Index), nil
		}}
		var list []models.ToolCall
		for i := range size {
			list = append(list, models.ToolCall{ID: fmt.Sprintf("call-%d", i), Name: "count", Arguments: jsontext.Value(fmt.Sprintf(`{"index":%d}`, i))})
		}
		first, last := calls(list...), text("finished")
		first.Usage.OutputTokens, last.Usage.OutputTokens = 1, 1
		h := newHarness(t, replies(first, last), tool)
		answer, err := h.run(t.Context())
		if err != nil || answer != "finished" {
			t.Fatal(size, err)
		}
		slices.Sort(completed)
		if len(completed) != size || int(tool.calls.Load()) != size {
			t.Fatal(size, completed)
		}
		for i, done := range completed {
			if i != done {
				t.Error("call repeated or skipped", i, done)
			}
		}
		index := 0
		for _, message := range h.turn.History {
			if message.Role == "tool" {
				want := fmt.Sprintf("call-%d", index)
				if message.ToolCallID == nil || *message.ToolCallID != want {
					t.Error(index, message.ToolCallID)
				}
				index++
			}
		}
		if index != size {
			t.Error(index, size)
		}
		assertUsageAttempts(t, h, 2)
	}
}

func TestMainRepliesAndContinuationsAboveOneMiB(t *testing.T) {
	chunk := strings.Repeat("é", 16384)
	expected := strings.Repeat(chunk, 33)
	for _, streamed := range []bool{false, true} {
		reply := text(expected)
		reply.Usage.OutputTokens = 1
		step := models.Step{Reply: reply}
		if streamed {
			step.Deltas = slices.Repeat([]string{chunk}, 33)
		}
		h := newHarness(t, []models.Step{step})
		answer, err := h.run(t.Context())
		if err != nil || answer != expected || h.turn.History[len(h.turn.History)-1].Text != expected {
			t.Fatal("large reply was changed", streamed, len(answer), err)
		}
		var deltas strings.Builder
		for _, event := range h.events {
			if delta, ok := event.(protocol.TextDeltaEvent); ok {
				deltas.WriteString(delta.Text)
			}
		}
		want := ""
		if streamed {
			want = expected
		}
		if deltas.String() != want {
			t.Error("streamed text differs", streamed, deltas.Len())
		}
		assertUsageAttempts(t, h, 1)
	}
	first, second, last := text(strings.Repeat("a", 600000)), text(strings.Repeat("b", 600000)), text("done")
	first.Truncated, second.Truncated = true, true
	first.Usage.OutputTokens, second.Usage.OutputTokens, last.Usage.OutputTokens = 1, 1, 1
	h := newHarness(t, replies(first, second, last))
	answer, err := h.run(t.Context())
	want := first.Text + second.Text + "done"
	if err != nil || answer != want || h.turn.History[len(h.turn.History)-1].Text != want {
		t.Fatal("continuation text differs", len(answer), err)
	}
	assertUsageAttempts(t, h, 3)
}

func TestLargeToolGroupHonorsQuotaAndCancellation(t *testing.T) {
	for _, early := range []bool{false, true} {
		for _, quota := range []uint32{0, 2, 16} {
			synctest.Test(t, func(t *testing.T) {
				var active, highest atomic.Int32
				var mu sync.Mutex
				var started []int
				tool := &testTool{name: "search", parallel: true, soon: early, run: func(_ context.Context, arguments string) (string, error) {
					var params struct {
						N int `json:"n"`
					}
					if err := json.Unmarshal([]byte(arguments), &params); err != nil {
						return "", err
					}
					n := params.N
					current := active.Add(1)
					for old := highest.Load(); current > old && !highest.CompareAndSwap(old, current); old = highest.Load() {
					}
					mu.Lock()
					started = append(started, n)
					mu.Unlock()
					time.Sleep(10 * time.Millisecond)
					active.Add(-1)
					return fmt.Sprintf("found %d", n), nil
				}}
				var list []models.ToolCall
				for i := range 50 {
					list = append(list, models.ToolCall{ID: fmt.Sprintf("call-%d", i), Name: "search", Arguments: jsontext.Value(fmt.Sprintf(`{"n":%d}`, i))})
				}
				h := newHarness(t, replies(calls(list...), text("done")), tool)
				if quota != 0 {
					h.agent.SetProcessQuota(quota)
				}
				answer, err := h.run(t.Context())
				limit := int32(8)
				if quota == 2 {
					limit = 2
				}
				if err != nil || answer != "done" || highest.Load() != limit || len(started) != 50 {
					t.Fatal(early, quota, highest.Load(), len(started), err)
				}
				slices.Sort(started)
				outputs := h.outputs()
				if len(outputs) != 50 {
					t.Fatal(len(outputs))
				}
				for i, n := range started {
					if i != n || outputs[i] != fmt.Sprintf("found %d", i) {
						t.Error(i, n, outputs[i])
					}
				}
			})
		}
		synctest.Test(t, func(t *testing.T) {
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			var started atomic.Int32
			tool := &testTool{name: "search", parallel: true, soon: early, run: func(ctx context.Context, _ string) (string, error) {
				started.Add(1)
				<-ctx.Done()
				return "", ctx.Err()
			}}
			var list []models.ToolCall
			for i := range 50 {
				list = append(list, call(fmt.Sprintf("call-%d", i), "search"))
			}
			h := newHarness(t, replies(calls(list...)), tool)
			time.AfterFunc(200*time.Millisecond, cancel)
			if _, err := h.run(ctx); err == nil || started.Load() != 8 {
				t.Error(early, started.Load(), err)
			}
		})
	}
}
