package models

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func planValue(p ReasoningPlan, ok bool) any {
	if !ok {
		return nil
	}
	wire := []any{}
	for effort := EffortNone; effort <= EffortMax; effort++ {
		if value, ok := p.Wire(effort); ok {
			wire = append(wire, value)
		} else {
			wire = append(wire, nil)
		}
	}
	var off any
	if value, ok := p.OffWire(); ok {
		off = value
	}
	styles := []string{"Responses", "Chat", "DeepSeek", "AnthropicAdaptive", "AnthropicBudget"}
	supported := append([]ReasoningEffort{}, p.Supported...)
	return map[string]any{"supported": supported, "style": styles[p.Style], "wire": wire,
		"effort": p.SupportsReasoningEffort, "off": off, "omitted": p.OffOmitted(), "text": p.SupportedText()}
}

func coreCase(t *testing.T, input []byte) any {
	var c struct {
		Fn      string         `json:"fn"`
		ID      string         `json:"id"`
		Name    string         `json:"name"`
		Efforts []string       `json:"efforts"`
		Request jsontext.Value `json:"request"`
		Reply   jsontext.Value `json:"reply"`
	}
	if err := json.Unmarshal(input, &c); err != nil {
		t.Fatal(err)
	}
	switch c.Fn {
	case "catalog":
		var rows []any
		for _, m := range AllModels() {
			// The first column is the name. The entry uses the stored form.
			rows = append(rows, []any{string(m.Provider), m.ID, m, ReasoningLevels(m),
				planValue(PlanFromCatalog(m.Provider, m, false)), planValue(PlanFromCatalog(m.Provider, m, true))})
		}
		return rows
	case "discovery":
		return planValue(PlanFromDiscovery(c.ID, c.Efforts), true)
	case "kind":
		k, ok := ParseKind(c.Name)
		if !ok {
			return nil
		}
		return []any{string(k), k, k.APIKeyVariable(), k.BillingLabel(), k.CredentialID(),
			k.Subscription(), k.IsCommandCode(), k.SupportsDeviceLogin()}
	case "request":
		var r Request
		if err := json.Unmarshal(c.Request, &r); err != nil {
			t.Fatal(err)
		}
		composition, _ := r.CompositionChars()
		lengths, digests := []any{}, []any{}
		for _, m := range r.Messages {
			n, _ := m.ContentLen()
			lengths = append(lengths, n)
			list := []string{}
			for _, image := range m.Images {
				list = append(list, image.Digest())
			}
			digests = append(digests, list)
		}
		check := map[string]any{"Ok": nil}
		if err := r.CheckBudget(ScriptedModel()); err != nil {
			check = map[string]any{"Err": err.Error()}
		}
		return []any{composition, r.EstimatedTokens(), lengths, digests, check, r.Messages}
	case "reply":
		var r Reply
		if err := json.Unmarshal(c.Reply, &r); err != nil {
			t.Fatal(err)
		}
		return []any{AssistantMessage(r, true), AssistantMessage(r, false), r, r.Usage.PromptTokens()}
	}
	t.Fatal(c.Fn)
	return nil
}

func TestCoreMatchesRust(t *testing.T) {
	data, err := os.ReadFile("testdata/core.txt")
	if err != nil {
		t.Fatal(err)
	}
	lines := bytes.Split(bytes.TrimSuffix(data, []byte("\n")), []byte("\n"))
	for i := 0; i+1 < len(lines); i += 2 {
		got, err := protocol.Encode(coreCase(t, lines[i]))
		if err != nil {
			t.Fatal(err)
		}
		if want := lines[i+1]; !bytes.Equal(got, want) {
			at := 0
			for at < len(got) && at < len(want) && got[at] == want[at] {
				at++
			}
			from := max(at-80, 0)
			t.Errorf("input %.200s\n got %.200s\nwant %.200s", lines[i], got[from:], want[from:])
		}
	}
}

func TestCatalogMatchesReference(t *testing.T) {
	want := map[string]string{
		"catalog.json":     "cec81266226383d8fd5bd3c8e814e23f7abce71c1d84be252d56bb74b764c5a4",
		"commandcode.json": "ff1f0d3fb243dae07763693d769a134b4fa641a0b1133c53815b8f357239ac67",
		"opencode-go.json": "d258abf8886b83d0fd10d3a9d0bfa3bc7fbf8b69161a419a6ab6ac6f7d3c0bb6",
	}
	files, err := filepath.Glob("data/*.json")
	if err != nil || len(files) != len(want) {
		t.Fatal(files, err)
	}
	for _, file := range files {
		data, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		if got := fmt.Sprintf("%x", sha256.Sum256(data)); got != want[filepath.Base(file)] {
			t.Error(file, "differs from the captured reference", got)
		}
	}
}

func TestEveryBundledModelIsValid(t *testing.T) {
	for _, m := range bundled() {
		if !ValidCatalogModel(m) {
			t.Error(m.Provider, m.ID)
		}
	}
	defer func() { extraStore.models = nil }()
	bad := CatalogModel{Provider: Codex, ID: "x", Name: "x", API: "openai-responses", ContextTokens: 2000, OutputTokens: 1}
	if ExtendCatalog([]CatalogModel{bad, bundled()[0]}) != 0 {
		t.Error("an invalid or bundled entry was added")
	}
	good := bad
	good.API = "openai-codex-responses"
	if ExtendCatalog([]CatalogModel{good, good}) != 1 {
		t.Error("a new entry was not added once")
	}
	if _, ok := FindModel(Codex, "x"); !ok {
		t.Error("the new entry is missing")
	}
}

func TestErrorRules(t *testing.T) {
	seconds := func(n time.Duration) *time.Duration { d := n * time.Second; return &d }
	rejected := func(status int, retry *time.Duration) *Error {
		return &Error{Kind: ProviderRejected, Status: status, Message: "request rejected", RetryAfter: retry}
	}
	for _, c := range []struct {
		err          *Error
		retry, route bool
	}{
		{rejected(401, nil), false, true}, {rejected(404, nil), false, true},
		{rejected(408, nil), true, false}, {rejected(429, nil), false, false},
		{rejected(503, seconds(2)), true, false}, {rejected(503, seconds(3)), false, false},
		{ProviderError("x"), true, false}, {ErrIdleTimeout, true, false}, {ErrEmptyReply, true, false},
		{ErrStoreBusy, true, false}, {&Error{Kind: IncompleteToolCall}, true, false},
		{ErrQuota, false, false}, {ErrCancelled, false, false}, {ErrContextLimit, false, false},
		{InvalidError(NoAPIKey), false, true}, {InvalidError("other"), false, false},
		{&Error{Kind: RetryExhausted, Attempts: 3, Source: InvalidError(NoModelList)}, false, true},
	} {
		if c.err.CanRetry() != c.retry || c.err.IsRouteUnavailable() != c.route {
			t.Errorf("%v: retry %v route %v", c.err, c.err.CanRetry(), c.err.IsRouteUnavailable())
		}
	}
	wrapped := &Error{Kind: RetryExhausted, Attempts: 3, Source: ErrQuota}
	if !wrapped.IsQuota() || wrapped.IsContextLimit() || !errors.Is(wrapped, ErrQuota) {
		t.Error("wrapped quota")
	}
	if ProviderError("x").RetryDelay(1) != 200*time.Millisecond || ProviderError("x").RetryDelay(9) != 800*time.Millisecond {
		t.Error("delay")
	}
	if got := string(wrapped.Diagnostic()); got != `{"attempts":3,"kind":"retry_exhausted","source":{"kind":"quota"}}` {
		t.Error(got)
	}
	if long := ProviderError(strings.Repeat("é", 500)).Diagnostic(); len([]rune(string(long))) > 300 {
		t.Error("diagnostic text is not bounded")
	}
}

func TestScriptedProvider(t *testing.T) {
	var step Step
	if err := json.Unmarshal([]byte(`{"deltas":["a"],"reasoning":"r"}`), &step); err != nil {
		t.Fatal(err)
	}
	provider := NewScripted([]Step{step, {DelayMS: 10_000}})
	events := make(chan Event, 8)
	reply, err := provider.Stream(context.Background(), Request{}, events)
	if err != nil || reply.Reasoning != "r" || len(events) != 3 {
		t.Fatal(reply, err, len(events))
	}
	if provider.AssertFinished() == nil {
		t.Error("a remaining step was not reported")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Millisecond)
	defer cancel()
	if _, err := provider.Stream(ctx, Request{}, events); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if _, err := provider.Stream(context.Background(), Request{}, events); err == nil {
		t.Error("an exhausted script gave a reply")
	}
}
