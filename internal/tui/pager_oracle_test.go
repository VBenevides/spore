package tui

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/v2"
	"math/rand/v2"
	"os"
	"os/exec"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

type pagerAction struct {
	Op        string `json:"op"`
	Session   string `json:"session"`
	Turn      string `json:"turn"`
	Text      string `json:"text"`
	Index     uint   `json:"index"`
	Total     uint   `json:"total"`
	Offset    uint   `json:"offset"`
	Follow    bool   `json:"follow"`
	Reasoning bool   `json:"reasoning"`
}

func pagerSummary(p *Pager) map[string]any {
	pair := func(v *PagePosition) any {
		if v == nil {
			return nil
		}
		return [2]uint{v.Index, v.Total}
	}
	target := func(v *PageTarget) any {
		if v == nil {
			return nil
		}
		return []any{v.Session, v.Index}
	}
	var live any
	if p.Live != nil {
		live = map[string]any{"session": p.Live.Session, "turn": p.Live.Turn, "text": p.Live.Text, "reasoning": p.Live.Reasoning, "finished": p.Live.Finished}
	}
	current, total := p.DisplayPage()
	return map[string]any{"index": p.Index, "total": p.Total, "main_total": p.MainTotal, "prompt_id": p.PromptID, "favorite": p.Favorite, "archived": p.Archived, "detached": p.Detached, "registry": p.DetachedPages, "pending": pair(p.PendingDetached), "pending_page": pair(p.PendingDetachedPage), "pending_session": p.PendingDetachedSession, "view": p.ViewDetached, "session": p.Session, "origin": p.Origin, "follow": p.FollowLatest, "text": p.Text, "offset": p.Offset, "next_offset": p.NextOffset, "scroll": p.Scroll, "read": p.ReadDetached, "sections": p.Sections, "display": [2]uint{current, total}, "next": target(p.NextDetachedTarget()), "previous": target(p.PreviousDetachedTarget()), "target": target(p.DetachedTarget()), "live_sections": p.LiveSections(), "live": live}
}
func applyPagerAction(t *testing.T, p *Pager, a pagerAction) {
	t.Helper()
	page := protocol.Page{Index: a.Index, PromptID: uint64(a.Index) + 1, Detached: true}
	switch a.Op {
	case "confirm":
		p.Confirm(page, a.Total)
	case "begin":
		p.BeginDetached()
	case "clear":
		p.ClearPendingDetached()
	case "detach":
		p.Detach(a.Session)
	case "designate":
		p.Designate(page, a.Total)
	case "stream":
		p.BeginStream(a.Session, a.Turn)
	case "delta":
		p.StreamDelta(a.Turn, a.Text, a.Reasoning)
	case "discard":
		p.DiscardStream(a.Turn, a.Index, a.Total)
	case "finish":
		p.FinishStream(a.Turn, a.Text)
	case "read":
		p.ReadDetached = true
	case "take":
		p.TakeDetachedRead()
	case "load":
		raw, e := json.Marshal(map[string]any{"index": a.Index, "offset": a.Offset, "text": a.Text, "total": a.Total, "blocks": []Section{{Kind: "assistant", Text: a.Text}}})
		if e != nil {
			t.Fatal(e)
		}
		var session *string
		if a.Session != "" {
			session = &a.Session
		}
		if e = p.LoadFrom(raw, a.Follow, session); e != nil {
			t.Fatal(e)
		}
	case "scroll":
		p.Scroll = uint16(a.Index)
		p.TopPending = a.Follow
	}
}
func TestPagerRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_PAGER_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_PAGER_HELPER for original Rust pager oracle")
	}
	rng := rand.New(rand.NewPCG(42, 77))
	ops := []string{"confirm", "begin", "clear", "detach", "designate", "stream", "delta", "discard", "finish", "read", "take", "load", "scroll"}
	sessions := []string{"", "a", "b", "c"}
	texts := []string{"", "body", "猫🐈", "thinking\nnext"}
	var input bytes.Buffer
	expected := make([][]byte, 100)
	for i := range expected {
		p := NewPager()
		actions := make([]pagerAction, 64)
		views := []map[string]any{}
		for j := range actions {
			a := pagerAction{Op: ops[rng.IntN(len(ops))], Session: sessions[rng.IntN(4)], Turn: sessions[rng.IntN(4)], Text: texts[rng.IntN(4)], Index: uint(rng.IntN(6)), Total: uint(rng.IntN(8)), Offset: uint(rng.IntN(3)), Follow: rng.IntN(2) == 0, Reasoning: rng.IntN(2) == 0}
			actions[j] = a
			applyPagerAction(t, p, a)
			raw, e := json.Marshal(pagerSummary(p))
			if e != nil {
				t.Fatal(e)
			}
			var view map[string]any
			if e = json.Unmarshal(raw, &view); e != nil {
				t.Fatal(e)
			}
			views = append(views, view)
		}
		raw, e := json.Marshal(actions)
		if e != nil {
			t.Fatal(e)
		}
		input.Write(raw)
		input.WriteByte('\n')
		raw, e = json.Marshal(views)
		if e != nil {
			t.Fatal(e)
		}
		expected[i], e = protocol.Canonical(raw)
		if e != nil {
			t.Fatal(e)
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, helper)
	cmd.Stdin = &input
	out, e := cmd.Output()
	if e != nil {
		t.Fatal(e)
	}
	scanner := bufio.NewScanner(bytes.NewReader(out))
	scanner.Buffer(make([]byte, 4096), 8<<20)
	i := 0
	for scanner.Scan() {
		if i >= len(expected) {
			t.Fatal("extra result")
		}
		got, e := protocol.Canonical(scanner.Bytes())
		if e != nil {
			t.Fatal(e)
		}
		if !bytes.Equal(got, expected[i]) {
			t.Fatalf("case %d mismatch\nRust: %.2000s\nGo: %.2000s", i, got, expected[i])
		}
		i++
	}
	if scanner.Err() != nil || i != len(expected) {
		t.Fatal(i, scanner.Err())
	}
}
