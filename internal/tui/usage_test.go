package tui

import (
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const usageResult = `"result":{"accounts":[
 {"provider":"openai","account_id":"abcdefgh","label":null,"kind":"api_key","active":false,"status":"ok","cooldown_until":0,"quota":{},"local":{}},
 {"provider":"codex","account_id":"c1","label":"work","kind":"oauth","active":true,"status":"quota","cooldown_until":0,"quota":{"five_hour":{"remaining_percent":5,"resets_at":1}},"local":{"seven_days":{"interactions":3,"input_tokens":1500,"output_tokens":20}}}]}`

func TestUsageSectionSortsAndExpandsRows(t *testing.T) {
	a, sender := readyApp(t)
	a.canvas.Screen.(tcell.SimulationScreen).SetSize(100, 40)
	a.enter("/usage")
	if sender.last() != (protocol.GetSettingsCommand{}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"revision":1,"entries":[]}`)
	if sender.last() != (protocol.UsageCommand{}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, usageResult)
	screen := a.text()
	first, second := strings.Index(screen, "▸✓ codex"), strings.Index(screen, "openai")
	if first < 0 || second < first || !strings.Contains(screen, "ready") {
		t.Fatal(screen)
	}
	a.typeText(" ")
	if screen = a.text(); !strings.Contains(screen, "7d: 3 interactions") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEsc, 0)
	if a.settings != nil {
		t.Fatal("window stayed open")
	}
}

func TestQuotaRefreshFollowsTheRoute(t *testing.T) {
	a, sender := readyApp(t)
	now := time.Now()
	a.refreshQuota(now)
	if len(sender.commands) != 0 {
		t.Fatal("read without a route")
	}
	a.state.setSnapshotField("provider", "codex")
	a.refreshQuota(now)
	a.refreshQuota(now.Add(time.Hour))
	if len(sender.commands) != 1 {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, usageResult)
	if a.state.Quota == nil || a.state.Quota.AccountID != "c1" {
		t.Fatal(a.state.Quota)
	}
	a.refreshQuota(now.Add(time.Second))
	if len(sender.commands) != 1 {
		t.Fatal(sender.commands)
	}
	a.refreshQuota(now.Add(2 * time.Minute))
	if len(sender.commands) != 2 {
		t.Fatal(sender.commands)
	}
}
