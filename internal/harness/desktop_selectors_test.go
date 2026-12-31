package harness

import (
	"context"
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

const fakeWindows = `{"type":"root","nodes":[{"type":"output","nodes":[{"type":"workspace","name":"2","nodes":[
{"id":10,"type":"con","rect":{"x":1920,"y":0,"width":960,"height":1080},"pid":100,"visible":true,"app_id":"foot","name":"spore"},
{"id":20,"type":"con","rect":{"x":0,"y":0,"width":960,"height":1080},"pid":200,"visible":true,"focused":true,"app_id":null,"window_properties":{"class":"Editor"},"name":"Notes"}]}]}]}`

func TestComputerUseSelectsWindowsAndElements(t *testing.T) {
	tool, calls, _ := fakeDesktop(t)
	desktop := tool.run
	var requests []string
	reply := `{"elements":[{"path":[0,1],"role":"button","name":"Save","editable":false},{"path":[0,2],"role":"text","name":"Amount","editable":true}],"more":false}`
	tool.run = func(ctx context.Context, stdin, program string, arguments ...string) ([]byte, error) {
		switch {
		case program == "python3":
			if !slices.Equal(arguments, []string{"-I", "-c", desktopElementsHelper}) {
				t.Fatal(arguments[:2])
			}
			requests = append(requests, stdin)
			return []byte(reply), nil
		case strings.HasSuffix(strings.Join(arguments, " "), "get_tree"):
			return []byte(fakeWindows), nil
		}
		return desktop(ctx, stdin, program, arguments...)
	}
	run := func(arguments string) (string, error) {
		*calls = nil
		return tool.Execute(t.Context(), []byte(arguments), nil)
	}

	result, err := run(`{"action":"windows"}`)
	must(t, err)
	for _, want := range []string{`w10 foot \"spore\" workspace 2 (runs Spore, gets no input)`, `w20 Editor \"Notes\" workspace 2 (focused)`} {
		if !strings.Contains(result, want) {
			t.Fatal(result)
		}
	}
	// The screenshot shows the monitor of the window.
	result, err = run(`{"action":"focus","window":"w20","wait_ms":0}`)
	must(t, err)
	if (*calls)[0] != "swaymsg -- [con_id=20] focus" || !strings.Contains(result, `"monitor":"DP-3"`) {
		t.Fatal(*calls, result)
	}
	if _, err = run(`{"action":"click","ref":"e1"}`); err == nil || !strings.Contains(err.Error(), "elements action") {
		t.Fatal(err)
	}
	result, err = run(`{"action":"elements","window":"w20"}`)
	must(t, err)
	if !strings.Contains(result, `"e1 button \"Save\""`) || !strings.Contains(result, `"e2 text \"Amount\" (editable)"`) {
		t.Fatal(result)
	}

	reply, requests = `{}`, nil
	_, err = run(`{"action":"type","ref":"e2","text":"12","wait_ms":0}`)
	must(t, err)
	var request map[string]any
	must(t, json.Unmarshal([]byte(requests[0]), &request))
	if request["operation"] != "type" || request["pid"] != float64(200) || request["title"] != "Notes" || request["text"] != "12" || request["name"] != "Amount" {
		t.Fatal(requests)
	}
	reply = `{"error":"the window changed; list its elements again"}`
	if _, err = run(`{"action":"click","ref":"e1"}`); err == nil || !strings.Contains(err.Error(), "window changed") {
		t.Fatal(err)
	}

	// The window that runs Spore gets no element operation either.
	requests = nil
	for _, arguments := range []string{`{"action":"elements","window":"w10"}`, `{"action":"elements","window":"w99"}`,
		`{"action":"focus","window":"20] kill"}`, `{"action":"click","ref":"e1"}`, `{"action":"key","ref":"e1"}`} {
		if _, err := run(arguments); err == nil {
			t.Error(arguments)
		}
	}
	tool.own = map[int]bool{200: true}
	if _, err = run(`{"action":"elements","window":"w20"}`); err == nil || !strings.Contains(err.Error(), "runs Spore") {
		t.Fatal(err)
	}
	tool.own = map[int]bool{999: true}
	if _, err = run(`{"action":"elements","window":"w20"}`); err == nil || !strings.Contains(err.Error(), "cannot find the window") {
		t.Fatal(err)
	}
	if len(requests) != 0 {
		t.Fatal(requests)
	}
}

// fakeAtspi is one app with a window of a button, a text field and a hidden button.
const fakeAtspi = `import json, os
class StateType: SHOWING, EDITABLE = 1, 2
def log(*what):
    with open(os.environ["FAKE_ATSPI_LOG"], "a") as out: out.write(json.dumps(what) + "\n")
class States:
    def __init__(self, states): self.states = states
    def contains(self, state): return state in self.states
class Node:
    def __init__(self, role, name, *children, states=(1,), actions=(), pid=0):
        self.role, self.name, self.children, self.states, self.actions, self.pid = role, name, list(children), states, list(actions), pid
    def get_name(self): return self.name
    def get_description(self): return ""
    def get_role_name(self): return self.role
    def get_process_id(self): return self.pid
    def get_state_set(self): return States(self.states)
    def get_child_count(self): return len(self.children)
    def get_child_at_index(self, index): return self.children[index]
    def get_action_iface(self): return self if self.actions else None
    def get_n_actions(self): return len(self.actions)
    def get_action_name(self, index): return self.actions[index]
    def do_action(self, index):
        log("do", self.name, self.actions[index]); return True
    def get_editable_text_iface(self): return self if 2 in self.states else None
    def set_text_contents(self, text):
        log("set", self.name, text); return True
def set_timeout(*limits): pass
def get_desktop(index):
    frame = Node("frame", "Notes", Node("panel", "", Node("button", "Save", actions=("menu", "click")),
        Node("text", "Amount", states=(1, 2))), Node("button", "Hidden", states=(), actions=("click",)))
    return Node("desktop", "", Node("application", "editor", frame, pid=200))
`

// The real helper runs against a fake accessibility library.
func TestDesktopElementsHelper(t *testing.T) {
	python, err := exec.LookPath("python3")
	if err != nil {
		t.Skip("python3 is missing")
	}
	library := t.TempDir()
	repository := filepath.Join(library, "gi", "repository")
	must(t, os.MkdirAll(repository, 0o700))
	must(t, os.WriteFile(filepath.Join(library, "gi", "__init__.py"), []byte("def require_version(*versions): pass\n"), 0o600))
	must(t, os.WriteFile(filepath.Join(repository, "__init__.py"), nil, 0o600))
	must(t, os.WriteFile(filepath.Join(repository, "Atspi.py"), []byte(fakeAtspi), 0o600))
	log := filepath.Join(library, "log")
	run := func(request string) string {
		// Without -I, so that PYTHONPATH finds the fake library.
		command := exec.CommandContext(t.Context(), python, "-B", "-c", desktopElementsHelper)
		command.Env = []string{"PYTHONPATH=" + library, "FAKE_ATSPI_LOG=" + log}
		command.Stdin = strings.NewReader(request)
		out, err := command.CombinedOutput()
		if err != nil {
			t.Fatal(string(out), err)
		}
		return string(out)
	}
	listed := run(`{"operation":"list","pid":200,"title":"Notes"}`)
	var reply struct {
		Elements []computerElement `json:"elements"`
	}
	must(t, json.Unmarshal([]byte(listed), &reply))
	if len(reply.Elements) != 2 || reply.Elements[0].Name != "Save" || !reply.Elements[1].Editable || !slices.Equal(reply.Elements[1].Path, []int{0, 1}) {
		t.Fatal(listed)
	}
	run(`{"operation":"click","pid":200,"title":"Notes","path":[0,0],"role":"button","name":"Save"}`)
	run(`{"operation":"type","pid":200,"title":"Notes","path":[0,1],"role":"text","name":"Amount","text":"ação"}`)
	done, err := os.ReadFile(log)
	must(t, err)
	if want := "[\"do\", \"Save\", \"click\"]\n[\"set\", \"Amount\", \"a\\u00e7\\u00e3o\"]\n"; string(done) != want {
		t.Fatal(string(done))
	}
	for request, want := range map[string]string{
		`{"operation":"click","pid":200,"title":"Notes","path":[0,0],"role":"button","name":"Delete"}`: "window changed",
		`{"operation":"click","pid":200,"title":"Notes","path":[0,9],"role":"button","name":"Save"}`:   "window changed",
		`{"operation":"list","pid":300,"title":"Notes"}`:                                               `"code": "no_elements"`,
	} {
		if out := run(request); !strings.Contains(out, want) {
			t.Error(request, out)
		}
	}
}
