package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

type discoveryFixture struct {
	mu     sync.Mutex
	schema models.ToolDefinition
	calls  atomic.Int32
	resets atomic.Int32
}

func (f *discoveryFixture) Definition() models.ToolDefinition {
	f.mu.Lock()
	defer f.mu.Unlock()
	return cloneToolDefinition(f.schema)
}
func (*discoveryFixture) ReadOnly() bool  { return true }
func (f *discoveryFixture) ResetSession() { f.resets.Add(1) }
func (f *discoveryFixture) Execute(context.Context, jsontext.Value, sandbox.Environment) (string, error) {
	f.calls.Add(1)
	return "tool result", nil
}
func discoveryToolFixture(name string) *discoveryFixture {
	return &discoveryFixture{schema: models.ToolDefinition{Name: name, Description: "A reviewed tool.", Parameters: jsontext.Value(`{"type":"object"}`)}}
}
func TestToolDiscoveryVisibilityNeverGrantsAuthority(t *testing.T) {
	fixture := discoveryToolFixture("deferred")
	tools, err := ConfigureToolDiscovery([]agent.Tool{fixture, discoveryToolFixture("eager")}, []string{"deferred"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	deferred := tools[0].(*deferredTool)
	discovery := tools[2]
	if deferred.Exposed() {
		t.Fatal("deferred tool advertised before load")
	}
	if _, err := deferred.Execute(context.Background(), jsontext.Value(`{}`), nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("unloaded tool executed")
	}
	query, err := discovery.Execute(context.Background(), jsontext.Value(`{"type":"Tool","query":""}`), nil)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(query, "eager") || deferred.Exposed() || fixture.calls.Load() != 0 {
		t.Fatal("query exposed or executed a tool")
	}
	schema, err := discovery.Execute(context.Background(), jsontext.Value(`{"type":"Tool","load":"deferred"}`), nil)
	if err != nil {
		t.Fatal(err)
	}
	if !deferred.Exposed() || !jsonEqual([]byte(schema), mustJSON(fixture.Definition())) {
		t.Fatal("load returned wrong schema")
	}
	if err := policy.NewToolPolicy(policy.ModePlan, "discover_resources").Authorize(context.Background(), "deferred", true); err == nil {
		t.Fatal("schema load granted authority")
	}
	if result, err := deferred.Execute(context.Background(), jsontext.Value(`{}`), nil); err != nil || result != "tool result" {
		t.Fatal(err)
	}
	frozen := deferred.Definition()
	frozen.Parameters[0] = '['
	if deferred.Definition().Parameters[0] != '{' {
		t.Fatal("frozen schema aliases caller")
	}
	deferred.ResetSession()
	if deferred.Exposed() || fixture.resets.Load() != 1 {
		t.Fatal("new session retained schema visibility")
	}
}
func TestToolDiscoverySchemaChangesFailClosed(t *testing.T) {
	fixture := discoveryToolFixture("deferred")
	tools, err := ConfigureToolDiscovery([]agent.Tool{fixture}, []string{"deferred"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tools[1].Execute(context.Background(), jsontext.Value(`{"type":"Tool","load":"deferred"}`), nil); err != nil {
		t.Fatal(err)
	}
	fixture.mu.Lock()
	fixture.schema.Description = "changed"
	fixture.mu.Unlock()
	if _, err := tools[0].Execute(context.Background(), jsontext.Value(`{}`), nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("changed schema executed")
	}
	if tools[0].(agent.Hidden).Exposed() {
		t.Fatal("changed schema kept visibility")
	}
	if _, err := tools[1].Execute(context.Background(), jsontext.Value(`{"type":"Tool","load":"deferred"}`), nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("changed schema loaded")
	}
	if fixture.calls.Load() != 0 {
		t.Fatal("schema-change check ran underlying tool")
	}
}
func TestToolDiscoveryBoundsSortAndStrictArguments(t *testing.T) {
	input := []agent.Tool{}
	names := []string{}
	for i := 29; i >= 0; i-- {
		name := fmt.Sprintf("tool_%02d", i)
		input = append(input, discoveryToolFixture(name))
		names = append(names, name)
	}
	tools, err := ConfigureToolDiscovery(input, names, nil)
	if err != nil {
		t.Fatal(err)
	}
	discovery := tools[len(tools)-1]
	result, err := discovery.Execute(context.Background(), jsontext.Value(`{"type":"Tool","query":"TOOL"}`), nil)
	if err != nil {
		t.Fatal(err)
	}
	value, _ := parseTextObject(result)
	results, _ := objectArray(value, "results")
	if len(results) != 20 {
		t.Fatal("discovery result limit")
	}
	first, _ := parseObject(results[0])
	last, _ := parseObject(results[19])
	if name, _ := objectString(first, "name"); name != "tool_00" {
		t.Fatal("catalog order changed")
	}
	if name, _ := objectString(last, "name"); name != "tool_19" {
		t.Fatal("catalog limit changed")
	}
	for _, args := range []string{`null`, `{}`, `{"query":""}`, `{"type":"Tool","load":""}`, `{"type":"Tool","load":"disabled"}`, `{"type":"Tool","load":"tool_00","query":""}`, `{"type":"Tool","query":"","unknown":"x"}`, `{"type":"Tool","query":1}`} {
		if _, err := discovery.Execute(context.Background(), jsontext.Value(args), nil); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal("invalid discovery args accepted", args, err)
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := discovery.Execute(ctx, jsontext.Value(`{"type":"Tool","query":""}`), nil); !errors.Is(err, sandbox.ErrCancelled) {
		t.Fatal(err)
	}
	for _, selection := range [][]string{{"missing"}, {"tool_00", "tool_00"}, {"discover_resources"}, {"discover_tools"}, {"resources"}} {
		if _, err := ConfigureToolDiscovery(input, selection, nil); !errors.Is(err, sandbox.ErrDenied) {
			t.Fatal("invalid selection accepted")
		}
	}
	oversized := discoveryToolFixture("big")
	oversized.schema.Description = strings.Repeat("x", 16001)
	if _, err := ConfigureToolDiscovery([]agent.Tool{oversized}, []string{"big"}, nil); !errors.Is(err, sandbox.ErrDenied) {
		t.Fatal("oversized schema accepted")
	}
}
func TestToolDiscoveryConcurrentLoadAndReset(t *testing.T) {
	tools, err := ConfigureToolDiscovery([]agent.Tool{discoveryToolFixture("deferred")}, []string{"deferred"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	var group sync.WaitGroup
	for range 8 {
		group.Go(func() {
			for range 20 {
				_, err := tools[1].Execute(context.Background(), jsontext.Value(`{"type":"Tool","load":"deferred"}`), nil)
				testutil.Check(t, err)
				tools[0].(agent.SessionResetter).ResetSession()
				_, err = tools[1].Execute(context.Background(), jsontext.Value(`{"type":"Tool","query":""}`), nil)
				testutil.Check(t, err)
			}
		})
	}
	group.Wait()
}

type guidedFixture struct{ *discoveryFixture }

func (guidedFixture) PromptSnippet() string { return "Use it well." }

func TestToolDiscoveryShortensTextAndKeepsGuidance(t *testing.T) {
	fixture := discoveryToolFixture("long_meta")
	fixture.schema.Description = strings.Repeat("d", 300)
	guided, err := ConfigureToolDiscovery([]agent.Tool{guidedFixture{fixture}}, []string{"long_meta"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got := guided[0].(agent.Snippeter).PromptSnippet(); got != "Use it well." {
		t.Fatal("guidance", got)
	}
	tools, err := ConfigureToolDiscovery([]agent.Tool{fixture}, []string{"long_meta"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	result, err := tools[1].Execute(context.Background(), jsontext.Value(`{"type":"Tool","query":""}`), nil)
	if err != nil || !strings.Contains(result, "…") || strings.Contains(result, strings.Repeat("d", 200)) {
		t.Fatal("short description", result, err)
	}
	loaded, err := tools[1].Execute(context.Background(), jsontext.Value(`{"type":"Tool","load":"long_meta"}`), nil)
	if err != nil || !strings.Contains(loaded, fixture.schema.Description) {
		t.Fatal("full schema", err)
	}
}
