package computeruse

import (
	"bufio"
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"math"
	"os"
	"os/exec"
	"reflect"
	"strings"
	"testing"
	"time"
)

type counter struct{ calls int }

func (c *counter) Call(call *ValidatedCall) (jsontext.Value, *EngineError) {
	c.calls++
	return jsontext.Value(`"accepted"`), nil
}
func encoded(t *testing.T, v any) jsontext.Value {
	t.Helper()
	b, e := json.Marshal(v)
	if e != nil {
		t.Fatal(e)
	}
	return b
}
func fixtureActions() []string {
	return []string{
		`{"type":"click","element":{"snapshot_id":"snap_fixture","ref":"e1"}}`,
		`{"type":"click","point":{"frame_id":"frame_fixture","x_px":0,"y_px":12.5},"button":"left","count":1}`,
		`{"type":"move","point":{"frame_id":"frame_fixture","x_px":0,"y_px":12.5}}`,
		`{"type":"scroll","delta_x":0,"delta_y":-2,"target":{"snapshot_id":"snap_fixture","ref":"e1"}}`,
		`{"type":"type_text","text":"Unicode café\nline two","require_focus":true}`,
		`{"type":"keypress","keys":["Control","a"]}`,
		`{"type":"activate","element":{"snapshot_id":"snap_fixture","ref":"e1"}}`,
		`{"type":"set_value","element":{"snapshot_id":"snap_fixture","ref":"e1"},"value":"value"}`,
		`{"type":"focus_window","window_id":"win_fixture"}`,
		`{"type":"wait_for","condition":{"type":"focused","window_id":"win_fixture"},"timeout_ms":100}`,
		`{"type":"wait_for","condition":{"type":"exists","element":{"snapshot_id":"snap_fixture","ref":"e1"}},"timeout_ms":100}`,
		`{"type":"wait_for","condition":{"type":"value_equals","element":{"snapshot_id":"snap_fixture","ref":"e1"},"value":"ready"},"timeout_ms":100}`,
	}
}
func executeFixture(actions ...string) string {
	return `{"request_id":"req_fixture","session_id":"ses_fixture","observation_id":"obs_fixture","target":{"window_id":"win_fixture"},"delivery":"foreground","actions":[` + strings.Join(actions, ",") + `],"deadline_ms":5000}`
}
func requestFixtures() map[Tool][]string {
	return map[Tool][]string{
		ToolSession: {`{"operation":"open","mode":"desktop","requested_access":"read_only"}`, `{"operation":"status","session_id":"ses_fixture"}`, `{"operation":"capabilities","session_id":"ses_fixture"}`, `{"operation":"cancel","session_id":"ses_fixture"}`, `{"operation":"close","session_id":"ses_fixture"}`},
		ToolObserve: {`{"operation":"list_windows","session_id":"ses_fixture"}`, `{"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"accessibility":true},"tree":{"detail":"compact","interactive_only":true,"max_nodes":500,"max_bytes":16384}}`, `{"operation":"search_tree","session_id":"ses_fixture","snapshot_id":"snap_fixture","query":""}`, `{"operation":"tree_page","session_id":"ses_fixture","snapshot_id":"snap_fixture","offset":0,"limit":500}`},
	}
}
func callFixture(tool Tool, s, version string, elapsed time.Duration) (int, *EngineError) {
	c := new(counter)
	now := time.Now()
	_, e := InvokeJSON(c, tool, []byte(s), version, now, now.Add(elapsed))
	return c.calls, e
}
func assertAllowed(t *testing.T, tool Tool, s string, want bool) {
	t.Helper()
	n, e := callFixture(tool, s, "1.0", 0)
	if (e == nil) != want || n != map[bool]int{true: 1, false: 0}[want] {
		t.Fatalf("accepted=%v calls=%d error=%v fixture=%s", want, n, e, s)
	}
	if e != nil && e.Dispatched != NotDispatched {
		t.Fatal(e)
	}
}
func TestStrictUnions(t *testing.T) {
	for tool, fixtures := range requestFixtures() {
		for _, s := range fixtures {
			assertAllowed(t, tool, s, true)
			var m map[string]jsontext.Value
			_ = json.Unmarshal([]byte(s), &m)
			for key := range m {
				if key == "tree" || key == "image" {
					continue
				}
				clone := map[string]jsontext.Value{}
				for k, v := range m {
					if k != key {
						clone[k] = v
					}
				}
				assertAllowed(t, tool, string(encoded(t, clone)), false)
			}
			m["approved"] = jsontext.Value("true")
			assertAllowed(t, tool, string(encoded(t, m)), false)
		}
	}
	for _, s := range fixtureActions() {
		assertAllowed(t, ToolExecute, executeFixture(s), true)
		var m map[string]jsontext.Value
		_ = json.Unmarshal([]byte(s), &m)
		for _, field := range []string{"command", "executable", "script", "approved", "unexpected"} {
			m[field] = jsontext.Value(`"PRIVATE"`)
			assertAllowed(t, ToolExecute, executeFixture(string(encoded(t, m))), false)
			delete(m, field)
		}
		for key := range m {
			if key == "button" || key == "count" || key == "target" {
				continue
			}
			clone := map[string]jsontext.Value{}
			for k, v := range m {
				if k != key {
					clone[k] = v
				}
			}
			assertAllowed(t, ToolExecute, executeFixture(string(encoded(t, clone))), false)
		}
	}
}
func TestInvalidNestedUnionsAndBudgets(t *testing.T) {
	for _, a := range []string{`{"type":"click"}`, `{"type":"click","element":{"snapshot_id":"s","ref":"e"},"point":{"frame_id":"f","x_px":1,"y_px":1}}`, `{"type":"click","element":{"snapshot_id":"s","ref":"e","approved":true}}`, `{"type":"move","point":{"frame_id":"f","x_px":-1,"y_px":1}}`, `{"type":"wait_for","condition":{"type":"shell","command":"exec"},"timeout_ms":1}`, `{"type":"exec","path":"/usr/bin/sh"}`, `{"type":"keypress","keys":["a","a"]}`, `{"type":"keypress","keys":["\u0001"]}`, `{"type":"type_text","text":"x","require_focus":false}`, `{"type":"click","element":{"snapshot_id":"s","ref":"e"},"count":0}`} {
		assertAllowed(t, ToolExecute, executeFixture(a), false)
	}
	for _, n := range []int{0, 1, 8, 9} {
		a := make([]string, n)
		for i := range a {
			a[i] = fixtureActions()[0]
		}
		assertAllowed(t, ToolExecute, executeFixture(a...), n > 0 && n <= 8)
	}
	for _, v := range []struct {
		ms, elapsed int
		ok          bool
	}{{0, 0, false}, {1, 0, true}, {1, 1, false}, {5000, 4999, true}, {5000, 5000, false}, {30000, 0, true}, {30001, 0, false}} {
		s := strings.Replace(executeFixture(fixtureActions()[0]), `"deadline_ms":5000`, `"deadline_ms":`+string(encoded(t, v.ms)), 1)
		n, e := callFixture(ToolExecute, s, "1.0", time.Duration(v.elapsed)*time.Millisecond)
		if (e == nil) != v.ok || n != map[bool]int{true: 1, false: 0}[v.ok] {
			t.Fatal(v, e)
		}
		if e != nil && (e.RequestID == nil || *e.RequestID != "req_fixture") {
			t.Fatal(e)
		}
	}
	for _, v := range []string{"1.0", "1.1", "1.999999999", "2.0", "0.1", "01.0", "1.01", "1", "1.0.0", "1.-1", "1.1000000000"} {
		n, e := callFixture(ToolExecute, executeFixture(fixtureActions()[0]), v, 0)
		want := v == "1.0" || v == "1.1" || v == "1.999999999"
		if (e == nil) != want || n != map[bool]int{true: 1, false: 0}[want] {
			t.Fatal(v, e)
		}
	}
	for _, s := range []string{"", "é\n", strings.Repeat("x", MaxTextBytes), strings.Repeat("é", MaxTextBytes/2+1)} {
		a := `{"type":"type_text","text":` + string(encoded(t, s)) + `,"require_focus":true}`
		assertAllowed(t, ToolExecute, executeFixture(a), len(s) <= MaxTextBytes)
	}
	for _, coordinate := range []float64{math.NaN(), math.Inf(1), math.Inf(-1), -1} {
		_, err := NewAction(Move{Type: "move", Point: Point{FrameID: "f", XPX: coordinate}})
		if finite(coordinate) {
			if err != nil {
				t.Fatal(err)
			}
		} else if err == nil {
			t.Fatal("non-finite direct Go argument")
		}
	}
}
func TestEpochs(t *testing.T) {
	a, e := NewEpoch()
	if e != nil {
		t.Fatal(e)
	}
	b, e := NewEpoch()
	if e != nil {
		t.Fatal(e)
	}
	for _, k := range []Kind{KindSession, KindWindow, KindObservation, KindSnapshot, KindFrame} {
		id, e := a.Issue(k)
		if e != nil || !a.Accepts(k, id) || b.Accepts(k, id) || a.Accepts(k, id+"extra") {
			t.Fatal(id, e)
		}
		if e := a.Restart(); e != nil || a.Accepts(k, id) {
			t.Fatal(id, e)
		}
	}
	a.generation = math.MaxUint64
	id, _ := a.Issue(KindWindow)
	if a.Restart() == nil || !a.Accepts(KindWindow, id) {
		t.Fatal("epoch reused")
	}
}

// Optional differential check: the helper uses only the original local crate.
func TestRustContractOracle(t *testing.T) {
	program := os.Getenv("SPORE_RUST_COMPUTERUSE_HELPER")
	if program == "" {
		t.Skip("set SPORE_RUST_COMPUTERUSE_HELPER to the local Rust helper")
	}
	cmd := exec.Command(program)
	in, e := cmd.StdinPipe()
	if e != nil {
		t.Fatal(e)
	}
	out, e := cmd.StdoutPipe()
	if e != nil {
		t.Fatal(e)
	}
	if e = cmd.Start(); e != nil {
		t.Fatal(e)
	}
	defer func() {
		closeTestResource(t, in)
		if err := cmd.Wait(); err != nil {
			t.Error(err)
		}
	}()
	reader := bufio.NewReader(out)
	check := func(tool Tool, s string) {
		t.Helper()
		idx := map[Tool]int{ToolSession: 0, ToolObserve: 1, ToolExecute: 2}[tool]
		_, e := in.Write(append(encoded(t, map[string]any{"tool": idx, "arguments": s}), '\n'))
		if e != nil {
			t.Fatal(e)
		}
		line, e := reader.ReadBytes('\n')
		if e != nil {
			t.Fatal(e)
		}
		n, err := callFixture(tool, s, "1.0", 0)
		var got any
		if err == nil {
			got = "accepted"
			if n != 1 {
				t.Fatal(n)
			}
		} else {
			got = err
		}
		var a, b any
		_ = json.Unmarshal(bytes.TrimSpace(line), &a)
		_ = json.Unmarshal(encoded(t, got), &b)
		if !reflect.DeepEqual(a, b) {
			t.Fatalf("Rust=%s Go=%s for %s", line, encoded(t, got), s)
		}
	}
	for tool, fixtures := range requestFixtures() {
		for _, s := range fixtures {
			check(tool, s)
		}
	}
	for _, s := range fixtureActions() {
		check(ToolExecute, executeFixture(s))
		var m map[string]jsontext.Value
		_ = json.Unmarshal([]byte(s), &m)
		for k := range m {
			clone := map[string]jsontext.Value{}
			for key, v := range m {
				if key != k {
					clone[key] = v
				}
			}
			check(ToolExecute, executeFixture(string(encoded(t, clone))))
		}
		m["approved"] = jsontext.Value("true")
		check(ToolExecute, executeFixture(string(encoded(t, m))))
	}
	for n := range 1000 {
		s := executeFixture(fixtureActions()[n%len(fixtureActions())])
		if n%2 == 0 {
			s = strings.Replace(s, `"deadline_ms":5000`, `"deadline_ms":`+string(encoded(t, n%30002)), 1)
		} else {
			s = strings.Replace(s, "req_fixture", strings.Repeat("a", n%140), 1)
		}
		check(ToolExecute, s)
	}
}
