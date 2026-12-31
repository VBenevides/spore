package tui

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"math/rand/v2"
	"os"
	"os/exec"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestFooterRustOracle(t *testing.T) {
	helper := os.Getenv("SPORE_RUST_FOOTER_HELPER")
	if helper == "" {
		t.Skip("set SPORE_RUST_FOOTER_HELPER for local Rust footer oracle")
	}
	rng := rand.New(rand.NewPCG(7, 3))
	pick := func(values ...any) any { return values[rng.IntN(len(values))] }
	count := func() uint64 {
		return pick(uint64(0), uint64(1), uint64(999), uint64(1000), uint64(1049), uint64(1050), uint64(99999), uint64(999999), uint64(1000000), uint64(12345678), uint64(9999999999)).(uint64)
	}
	window := func() *protocol.QuotaWindow {
		if rng.IntN(3) == 0 {
			return nil
		}
		return &protocol.QuotaWindow{RemainingPercent: uint8(rng.IntN(101)), ResetsAt: pick(uint64(0), uint64(1), uint64(4102444800)).(uint64)}
	}
	type quotaInput struct {
		Provider string                `json:"provider"`
		Windows  protocol.AccountQuota `json:"windows"`
		Error    *string               `json:"error"`
	}
	type input struct {
		Snapshot map[string]any `json:"snapshot"`
		Ready    bool           `json:"ready"`
		Busy     bool           `json:"busy"`
		Status   string         `json:"status"`
		Input    uint64         `json:"input"`
		Output   uint64         `json:"output"`
		Read     uint64         `json:"read"`
		Write    uint64         `json:"write"`
		Context  uint64         `json:"context"`
		Jobs     int            `json:"jobs"`
		Services int            `json:"services"`
		Scroll   uint16         `json:"scroll"`
		Reset    bool           `json:"reset"`
		Details  bool           `json:"details"`
		Preset   string         `json:"preset"`
		Segments []string       `json:"segments"`
		Quota    *quotaInput    `json:"quota"`
		Width    int            `json:"width"`
	}
	values := map[string][]any{
		"mode":              {"plan", "exec", "act", "x\ty"},
		"provider":          {"", "openai", "codex", "proveedor-é-漢字"},
		"model":             {"", "m", "gpt-5.1-codex-max-with-a-very-long-name"},
		"workspace":         {"/nonexistent/a/b/c", "/nonexistent/" + string(bytes.Repeat([]byte("long/"), 30)), "/x"},
		"reasoning_effort":  {"low", "high", nil},
		"reasoning_efforts": {[]string{"low", "high"}, []string{}},
		"yolo":              {true, false},
		"adhd":              {true, false},
		"read_only_host":    {true, false},
		"approval_policy":   {"off", "on", "strict", "guarded", "permissive"},
		"context_used":      {0, 1, 500, 999999, 2000000},
		"context_limit":     {0, 1000, 128000, 1000000},
		"context_percent":   {0, 49.5, 80, 100, 130},
		"context_estimated": {true, false},
		"compact_limit":     {0, 800, 90000},
		"cost_usd":          {0, 0.004, 0.005, 1.5, 1234.567},
		"quota":             {map[string]any{"remaining_percent": 0}, map[string]any{"remaining_percent": 55}, map[string]any{}},
		"delegation":        {map[string]any{"enabled": true, "max_subagents": 4, "agents": []any{map[string]any{"status": "running"}}}, map[string]any{"enabled": false}},
		"isolation":         {map[string]any{"filesystem": true, "backend": "bubblewrap"}, map[string]any{"filesystem": false, "backend": "none"}},
	}
	workspaces := gitWorkspaces(t)
	for _, workspace := range workspaces {
		values["workspace"] = append(values["workspace"], workspace)
	}
	keys := make([]string, 0, len(values))
	for key := range values {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	segments := []string{"mode", "provider", "model", "quota", "cache_hit", "ctx", "cache", "tokens", "rate", "cost", "bad"}
	var cases []input
	var stream bytes.Buffer
	for range 6000 {
		c := input{
			Snapshot: map[string]any{}, Ready: rng.IntN(8) != 0, Busy: rng.IntN(3) == 0,
			Status: pick("", "Working", "Retrying in 5 s\nagain", string(bytes.Repeat([]byte("word "), 40))).(string),
			Input:  count(), Output: count(), Read: count(), Write: count(), Context: count(),
			Jobs: rng.IntN(3) * rng.IntN(60), Services: rng.IntN(3), Scroll: uint16(rng.IntN(3)), Reset: rng.IntN(4) == 0,
			Details: rng.IntN(4) != 0, Preset: pick("compact", "full", "minimal", "custom").(string), Width: rng.IntN(220),
		}
		for _, key := range keys {
			if rng.IntN(2) == 0 {
				c.Snapshot[key] = values[key][rng.IntN(len(values[key]))]
			}
		}
		for range rng.IntN(8) {
			c.Segments = append(c.Segments, segments[rng.IntN(len(segments))])
		}
		if c.Segments == nil {
			c.Segments = []string{}
		}
		if rng.IntN(3) == 0 {
			c.Quota = &quotaInput{Provider: pick("openai", "codex").(string), Windows: protocol.AccountQuota{FiveHour: window(), Weekly: window(), Monthly: window()}}
			if rng.IntN(5) == 0 {
				message := "no quota"
				c.Quota.Error = &message
			}
		}
		raw, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		stream.Write(append(raw, '\n'))
		cases = append(cases, c)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 200*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, helper)
	cmd.Stdin = &stream
	cmd.Stderr = os.Stderr
	output, err := cmd.Output()
	if err != nil {
		t.Fatal(err)
	}
	scanner := bufio.NewScanner(bytes.NewReader(output))
	i, failures, git := 0, 0, 0
	for ; scanner.Scan(); i++ {
		var want []string
		if err := json.Unmarshal(scanner.Bytes(), &want); err != nil {
			t.Fatal(err)
		}
		c := cases[i]
		if strings.Contains(want[0], "main") {
			git++
		}
		state := &ClientState{Preferences: DefaultPreferences(), Snapshot: map[string]jsontext.Value{}}
		for key, value := range c.Snapshot {
			raw, _ := json.Marshal(value)
			state.Snapshot[key] = raw
		}
		state.Ready, state.Busy, state.Status = c.Ready, c.Busy, c.Status
		state.InputTokens, state.OutputTokens, state.CacheReadTokens, state.CacheWriteTokens, state.ContextTokens = c.Input, c.Output, c.Read, c.Write, c.Context
		state.RunningJobs, state.RunningServices = c.Jobs, c.Services
		state.TranscriptScroll, state.CacheReset = c.Scroll, c.Reset
		state.Preferences.Colors = false
		state.Preferences.FooterDetails = c.Details
		state.Preferences.StatusPreset, _ = ParseStatusPreset(c.Preset)
		state.Preferences.StatusSegments = SanitizeSegmentNames(c.Segments)
		if c.Quota != nil {
			state.Quota = &ActiveQuota{Provider: c.Quota.Provider, AccountID: "a", Quota: c.Quota.Windows, Error: c.Quota.Error}
		}
		if workspace, _ := c.Snapshot["workspace"].(string); slices.Contains(workspaces, workspace) {
			for !state.RefreshFooterGit(time.Now()) {
				time.Sleep(time.Millisecond)
			}
		}
		got := FooterRowsASCII(state, c.Width, time.Now())
		if !slices.Equal(got, want) {
			if failures++; failures <= 6 {
				raw, _ := json.Marshal(c)
				t.Errorf("%s\nRust=%q\nGo=  %q", raw, want, got)
			}
		}
	}
	t.Log("cases", i, "differences", failures, "git rows", git)
	if git == 0 {
		t.Fatal("no git row")
	}
	if i != len(cases) {
		t.Fatal("results", i)
	}
}

// gitWorkspaces makes a clean, a changed, a detached, an unborn, and a broken repository.
func gitWorkspaces(t *testing.T) []string {
	t.Helper()
	root := t.TempDir()
	script := `set -e
git init -q -b main clean; cd clean; git config user.email a@b.c; git config user.name a
echo one >a; git add a; git commit -qm a; cd ..
cp -r clean changed; printf 'two\nthree\n' >>changed/a; echo new >changed/b
cp -r clean detached; git -C detached checkout -q --detach
git init -q -b a-very-long-branch-name-for-narrow-rows unborn
cp -r clean broken; echo junk >broken/.git/index; echo x >>broken/a`
	command := exec.Command("sh", "-c", script)
	command.Dir = root
	if output, err := command.CombinedOutput(); err != nil {
		t.Fatal(err, string(output))
	}
	return []string{root + "/clean", root + "/changed", root + "/detached", root + "/unborn", root + "/broken"}
}
