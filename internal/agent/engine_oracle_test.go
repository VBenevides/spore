package agent

import (
	"bufio"
	"cmp"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"reflect"
	"strconv"
	"strings"
	"testing"
	"testing/synctest"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

type oTool struct {
	name               string
	readOnly, parallel bool
}

func (t oTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{Name: t.name, Description: "Test " + t.name + ".", Parameters: jsontext.Value(`{"type":"object"}`)}
}
func (t oTool) ReadOnly() bool     { return t.readOnly }
func (t oTool) ParallelSafe() bool { return t.parallel }
func (t oTool) EarlyStart() bool   { return t.parallel }
func (t oTool) Execute(_ context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	var a struct {
		R string `json:"r"`
		N int    `json:"n"`
	}
	if err := json.Unmarshal(arguments, &a); err != nil {
		return "", err
	}
	switch a.R {
	case "fail":
		return "", &sandbox.Error{Kind: sandbox.KindFailed, Message: "it failed"}
	case "deny":
		return "", &sandbox.Error{Kind: sandbox.KindDenied, Message: "not here"}
	case "big":
		return strings.Repeat(t.name+" line é\n", max(a.N, 1)), nil
	}
	canonical := jsontext.Value(append([]byte(nil), arguments...))
	if err := canonical.Canonicalize(); err != nil {
		return "", err
	}
	return t.name + " " + string(canonical), nil
}

type oProvider struct {
	*models.Scripted
	steps    []map[string]jsontext.Value
	requests []any
}

func generic(v any) any {
	data, err := protocol.Encode(v)
	if err != nil {
		panic(err)
	}
	var out any
	if err := json.Unmarshal(data, &out); err != nil {
		panic(err)
	}
	return out
}

func (p *oProvider) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	p.requests = append(p.requests, generic(request))
	if len(p.steps) == 0 {
		return models.Reply{}, models.InvalidError("unexpected provider call; script exhausted")
	}
	step := p.steps[0]
	p.steps = p.steps[1:]
	str := func(k string) string {
		var s string
		if v, ok := step[k]; ok {
			if err := json.Unmarshal(v, &s); err != nil {
				panic(err)
			}
		}
		return s
	}
	send := func(e models.Event) error { return models.Send(ctx, events, e) }
	if err := send(models.FirstResponseEvent{}); err != nil {
		return models.Reply{}, err
	}
	if r := str("reasoning"); r != "" {
		if err := send(models.ReasoningDeltaEvent{Text: r}); err != nil {
			return models.Reply{}, err
		}
	}
	var deltas []string
	if v, ok := step["deltas"]; ok {
		if err := json.Unmarshal(v, &deltas); err != nil {
			panic(err)
		}
	}
	for _, d := range deltas {
		if err := send(models.TextDeltaEvent{Text: d}); err != nil {
			return models.Reply{}, err
		}
	}
	switch str("fail") {
	case "server":
		return models.Reply{}, models.ProviderError("server error")
	case "context":
		return models.Reply{}, models.ErrContextLimit
	case "idle":
		return models.Reply{}, models.ErrIdleTimeout
	}
	var reply models.Reply
	if err := json.Unmarshal(step["reply"], &reply); err != nil {
		panic(err)
	}
	return reply, nil
}

type oPolicy struct {
	NoContext
	p CompactionPolicy
}

func (o oPolicy) CompactionPolicy() (CompactionPolicy, bool) { return o.p, true }

var volatile = []string{"elapsed_ms", "duration_ms", "first_response_ms", "at", "state_sha256", "command_sha256"}

var renames = map[string]string{"started": "turn_started", "delta": "text_delta", "elapsed": "turn_elapsed", "finished": "turn_finished"}

// scrub removes clock values and null members.
func scrub(v any) any {
	switch x := v.(type) {
	case map[string]any:
		if name, ok := x["event"].(string); ok {
			if renames[name] != "" {
				x["event"] = renames[name]
			}
			if name == "context_size" {
				x["estimated"] = true
			}
		}
		for _, k := range volatile {
			delete(x, k)
		}
		for k, c := range x {
			if c == nil {
				delete(x, k)
			} else {
				x[k] = scrub(c)
			}
		}
	case []any:
		out := []any{}
		for _, c := range x {
			if m, ok := c.(map[string]any); ok && (m["event"] == "elapsed" || m["event"] == "turn_elapsed") {
				continue
			}
			out = append(out, scrub(c))
		}
		return out
	}
	return v
}

func first(path string, a, b any) string {
	if reflect.DeepEqual(a, b) {
		return ""
	}
	if x, ok := a.(map[string]any); ok {
		if y, ok := b.(map[string]any); ok {
			keys := map[string]bool{}
			for k := range x {
				keys[k] = true
			}
			for k := range y {
				keys[k] = true
			}
			for k := range keys {
				if d := first(path+"."+k, x[k], y[k]); d != "" {
					return d
				}
			}
		}
	}
	if x, ok := a.([]any); ok {
		if y, ok := b.([]any); ok {
			for i := range min(len(x), len(y)) {
				if d := first(path+"["+strconv.Itoa(i)+"]", x[i], y[i]); d != "" {
					return d
				}
			}
		}
	}
	as, _ := json.Marshal(a, json.Deterministic(true))
	bs, _ := json.Marshal(b, json.Deterministic(true))
	return path + "\n  rust " + clip(as) + "\n  go   " + clip(bs)
}

func clip(b []byte) string {
	if len(b) > 400 {
		return string(b[:400])
	}
	return string(b)
}

// The fixture holds turns that the Rust engine ran. ENGINE_CASES selects
// another file of cases. Clock values and verification hashes can differ.
func TestEngineMatchesRust(t *testing.T) {
	// The file holds Rust output. Go error strings differ from it on purpose.
	// The shorter PLAN refusal also changes two recorded sizes and one history hash.
	rustWording := strings.NewReplacer(
		"remain available.", "remain available",
		"Invalid Spore context history.", "invalid Spore context history",
		`"other_context_chars":1397`, `"other_context_chars":1396`,
		`"other_context_chars":1370`, `"other_context_chars":1369`,
		"2a8ad40c82cb880883af36c64eb2bc314c0acc498dc94054518c7e6561104df3",
		"15bdebe3bec49d9052ca28e07bff81e51e4e9e816a4f3c773d5b11b7b91ee47f")
	file, err := os.Open(cmp.Or(os.Getenv("ENGINE_CASES"), "testdata/engine.jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	lines := bufio.NewScanner(file)
	lines.Buffer(nil, 1<<28)
	failures := map[string]int{}
	total, bad := 0, 0
	for lines.Scan() {
		var line struct {
			In struct {
				Steps   []map[string]jsontext.Value `json:"steps"`
				Slim    bool                        `json:"slim"`
				Plan    bool                        `json:"plan"`
				Retries int                         `json:"retries"`
				Prompts []string                    `json:"prompts"`
				Trigger uint                        `json:"trigger"`
				Keep    uint                        `json:"keep"`
			} `json:"in"`
			Out any `json:"out"`
		}
		if err := json.Unmarshal([]byte(rustWording.Replace(lines.Text())), &line); err != nil {
			t.Fatal(err)
		}
		total++
		var got any
		synctest.Test(t, func(t *testing.T) {
			provider := &oProvider{Scripted: models.NewScripted(nil), steps: line.In.Steps}
			tools := []Tool{oTool{"read", true, true}, oTool{"list", true, false}, oTool{"edit", false, false}, oTool{"bash", false, false}}
			mode := policy.ModeExec
			if line.In.Plan {
				mode = policy.ModePlan
			}
			a, err := New(provider, tools, &sandbox.FakeEnvironment{}, policy.NewToolPolicy(mode, "read", "list", "edit", "bash"))
			if err != nil {
				t.Fatal(err)
			}
			if line.In.Slim {
				// The pinned oracle describes explicit legacy output, not host defaults.
				output := SourceSlim
				a.SetComposition(Composition{Preset: SourceSlim, ToolOutput: &output})
			}
			if err := a.SetRetries(line.In.Retries); err != nil {
				t.Fatal(err)
			}
			if line.In.Trigger != 0 {
				a.SetContext(oPolicy{p: CompactionPolicy{TriggerTokens: line.In.Trigger, KeepRecentTokens: line.In.Keep, SummaryTokens: 100}})
			}
			store := &memoryStore{}
			turn := &Turn{System: "system", Store: store}
			turns := []any{}
			for _, prompt := range line.In.Prompts {
				turn.Prompt = prompt
				events := make(chan Event, 100000)
				answer, err := a.Run(context.Background(), turn, events)
				close(events)
				list := []any{}
				for e := range events {
					m := map[string]any{"event": e.EventName()}
					if fields, ok := generic(e).(map[string]any); ok {
						for k, v := range fields {
							m[k] = v
						}
					}
					list = append(list, m)
				}
				if err != nil {
					turns = append(turns, map[string]any{"error": err.Error(), "events": list})
				} else {
					turns = append(turns, map[string]any{"answer": answer, "events": list})
				}
			}
			records := []any{}
			for _, r := range store.records {
				records = append(records, generic(r))
			}
			got = generic(map[string]any{"turns": turns, "records": records, "history": turn.History, "requests": provider.requests})
		})
		if d := first("", scrub(line.Out), scrub(got)); d != "" {
			bad++
			key := strings.SplitN(d, "\n", 2)[0]
			key = strings.Map(func(r rune) rune {
				if r >= '0' && r <= '9' {
					return -1
				}
				return r
			}, key)
			failures[key]++
			if failures[key] == 1 && len(failures) <= 8 {
				t.Log("case ", total, " ", d)
			}
		}
	}
	if bad != 0 {
		t.Error(bad, "of", total, failures)
	} else {
		t.Log(total, "cases equal")
	}
}
