package harness

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json/jsontext"
	"errors"
	"image"
	"image/png"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

var _ agent.ScreenTool = (*ComputerUse)(nil)

// Two monitors. Process 100 runs Spore and covers the left half of the second.
const fakeTree = `{"nodes":[{"nodes":[{"rect":{"x":1920,"y":0,"width":960,"height":1080},"pid":100,"visible":true,"focused":%t,"app_id":"foot","name":"spore","nodes":[],"floating_nodes":[]},
{"rect":{"x":2880,"y":0,"width":960,"height":1080},"pid":200,"visible":true,"focused":%t,"app_id":null,"name":"Editor","nodes":[],"floating_nodes":[]}],"floating_nodes":[]}],"floating_nodes":[]}`

func fakeDesktop(t *testing.T) (*ComputerUse, *[]string, *bool) {
	t.Setenv("TMUX", "")
	defaults := DefaultConfig()
	config := &defaults
	config.Workspace, config.StateDir = t.TempDir(), t.TempDir()
	var screen bytes.Buffer
	must(t, png.Encode(&screen, image.NewRGBA(image.Rect(0, 0, 1366, 768))))
	calls, ownFocus := &[]string{}, new(bool)
	tool := NewComputerUse(config)
	tool.sessionID, tool.own = func() string { return "s1" }, map[int]bool{100: true}
	tool.run = func(_ context.Context, stdin, program string, arguments ...string) ([]byte, error) {
		line := program + " " + strings.Join(arguments, " ")
		switch {
		case program == "grim":
			*calls = append(*calls, line)
			return screen.Bytes(), nil
		case strings.HasSuffix(line, "get_outputs"):
			return []byte(`[{"name":"DP-3","active":true,"focused":false,"rect":{"x":0,"y":0,"width":1920,"height":1080}},{"name":"DP-1","active":true,"focused":true,"rect":{"x":1920,"y":0,"width":1920,"height":1080}}]`), nil
		case strings.HasSuffix(line, "get_tree"):
			return []byte(strings.Replace(strings.Replace(fakeTree, "%t", map[bool]string{true: "true", false: "false"}[*ownFocus], 1), "%t", map[bool]string{true: "false", false: "true"}[*ownFocus], 1)), nil
		case strings.HasSuffix(line, "get_inputs"):
			return []byte(`[{"identifier":"9011:26214:ydotoold_virtual_device","name":"ydotoold virtual device","type":"keyboard"}]`), nil
		}
		if stdin != "" {
			line += " <" + stdin
		}
		*calls = append(*calls, line)
		return nil, nil
	}
	return tool, calls, ownFocus
}

// On GNOME the same actions go to the Spore Shell extension through busctl.
func TestComputerUseOnGNOME(t *testing.T) {
	tool, calls, _ := fakeDesktop(t)
	tool.gnome = true
	var screen bytes.Buffer
	// A monitor at scale 2 gives a picture that the tool must shrink.
	must(t, png.Encode(&screen, image.NewRGBA(image.Rect(0, 0, 3840, 2160))))
	tool.run = func(_ context.Context, _, program string, arguments ...string) ([]byte, error) {
		if program != "busctl" || len(arguments) < 8 {
			t.Fatal(program, arguments)
		}
		call := arguments[7:]
		answer := ""
		switch call[0] {
		case "Outputs":
			answer = `[{"name":"monitor-0","active":true,"focused":true,"rect":{"x":0,"y":0,"width":1920,"height":1080}}]`
		case "Tree":
			answer = `{"type":"root","nodes":[{"type":"workspace","name":"1","nodes":[` +
				`{"type":"con","id":7,"pid":100,"visible":true,"name":"spore","rect":{"x":0,"y":0,"width":960,"height":1080}},` +
				`{"type":"con","id":8,"pid":200,"visible":true,"focused":true,"name":"Editor","rect":{"x":960,"y":0,"width":960,"height":1080}}]}]}`
		case "Screenshot":
			*calls = append(*calls, strings.Join(call, " "))
			answer = base64.StdEncoding.EncodeToString(screen.Bytes())
		default:
			*calls = append(*calls, strings.Join(call, " "))
			return nil, nil
		}
		return mustJSON(map[string]any{"type": "s", "data": []string{answer}}), nil
	}
	run := func(arguments string) string {
		*calls = nil
		result, err := tool.Execute(t.Context(), []byte(arguments), nil)
		must(t, err)
		return result
	}
	if result := run(`{"action":"screenshot"}`); !strings.Contains(result, `"height":768`) || !strings.Contains(result, `"width":1366`) {
		t.Fatal(result)
	}
	for arguments, want := range map[string][]string{
		`{"action":"click","x":1000,"y":0,"wait_ms":0}`:                       {"Move ii 1406 0", "Button ub 1 true", "Button ub 1 false"},
		`{"action":"scroll","x":1000,"y":0,"direction":"up","wait_ms":0}`:     {"Move ii 1406 0", "Button ub 4 true", "Button ub 4 true", "Button ub 4 true"},
		`{"action":"type","text":"-ação","wait_ms":0}`:                        {"Type s -ação"},
		`{"action":"key","key":"ctrl+l","wait_ms":0}`:                         {"Key as 2 ctrl l"},
		`{"action":"focus","window":"w8","wait_ms":0}`:                        {"Focus t 8"},
		`{"action":"fill_submit","x":1000,"y":0,"text":"search","wait_ms":0}`: {"Move ii 1406 0", "Button ub 1 true", "Button ub 1 false", "Key as 2 ctrl a", "Type s search", "Key as 1 enter"},
	} {
		run(arguments)
		if got := (*calls)[:len(*calls)-1]; !slices.Equal(got, want) {
			t.Error(arguments, *calls)
		}
	}
	if _, err := tool.Execute(t.Context(), []byte(`{"action":"click","x":10,"y":10}`), nil); err == nil || !strings.Contains(err.Error(), "runs Spore") {
		t.Fatal(err)
	}
	tool.run = func(context.Context, string, string, ...string) ([]byte, error) {
		return nil, errors.New("busctl failed: Call failed: Object does not exist at path “/dev/spore/Desktop”")
	}
	if _, err := tool.Execute(t.Context(), []byte(`{"action":"screenshot"}`), nil); err == nil || !strings.Contains(err.Error(), "make gnome-extension") {
		t.Fatal(err)
	}
}

func TestComputerUseNeedsTheSporeWindow(t *testing.T) {
	tool, calls, _ := fakeDesktop(t)
	tool.own = map[int]bool{999: true}
	_, err := tool.Execute(t.Context(), []byte(`{"action":"screenshot"}`), nil)
	must(t, err)
	*calls = nil
	for _, arguments := range []string{`{"action":"click","x":1000,"y":0}`, `{"action":"type","text":"y"}`, `{"action":"key","key":"super+d"}`} {
		if _, err := tool.Execute(t.Context(), []byte(arguments), nil); err == nil || !strings.Contains(err.Error(), "cannot find the window") || len(*calls) != 0 {
			t.Fatal(arguments, *calls, err)
		}
	}
}

func TestComputerUseAsksUnlessApprovalsAreOff(t *testing.T) {
	defaults := DefaultConfig()
	defaults.Workspace = t.TempDir()
	guard, err := policy.NewGuard(defaults.GuardPolicy())
	must(t, err)
	toolPolicy := policy.NewToolPolicy(policy.ModeExec, "computer_use").WithGuard(policy.PermissionGuarded, guard)
	// Allow always covers every later action, not one point of the screen.
	for _, arguments := range []string{`{"action":"screenshot"}`, `{"action":"click","x":1,"y":2}`} {
		if _, scope, ok := ApprovalGrantKey(models.ToolCall{Name: "computer_use", Arguments: jsontext.Value(arguments)}); !ok || scope != "desktop" {
			t.Error(arguments, scope)
		}
	}
	for mode, want := range map[policy.ApprovalMode]policy.GuardAction{
		policy.ApprovalLax: policy.GuardAsk, policy.ApprovalStrict: policy.GuardAsk, policy.ApprovalOff: policy.GuardAllow,
	} {
		guard.SetApprovalPolicy(mode)
		if got, ok := toolPolicy.GuardDecision("computer_use", map[string]any{"action": "screenshot"}); !ok || got.Action != want {
			t.Error(mode, got.Action)
		}
	}
}

func TestComputerUseActsAndTakesAScreenshot(t *testing.T) {
	tool, calls, ownFocus := fakeDesktop(t)
	run := func(arguments string) (string, error) {
		*calls = nil
		return tool.Execute(t.Context(), []byte(arguments), nil)
	}
	if _, err := run(`{"action":"click","x":0,"y":0}`); err == nil || !strings.Contains(err.Error(), "screenshot first") {
		t.Fatal(err)
	}
	if _, ok := tool.Screen(); ok {
		t.Fatal("a screen before the first screenshot")
	}
	result, err := run(`{"action":"screenshot"}`)
	must(t, err)
	// The focused monitor, shrunk to 1366 pixels.
	if len(*calls) != 1 || (*calls)[0] != "grim -o DP-1 -s 0.711458 -t png -" {
		t.Fatal(*calls)
	}
	preview := protocol.ScreenshotPreview("computer_use", result)
	part, ok := tool.Screen()
	if !ok || len(preview) != 1 || part.Source == nil || *part.Source != preview[0] || !strings.Contains(result, `"focused_window":"Editor"`) {
		t.Fatal(result)
	}
	// Screenshot pixels become desktop coordinates of that monitor.
	_, err = run(`{"action":"click","x":1000,"y":0,"wait_ms":0}`)
	must(t, err)
	if want := []string{"swaymsg -- seat - cursor set 3326 0", "swaymsg -- seat - cursor press button1", "swaymsg -- seat - cursor release button1"}; !slices.Equal((*calls)[:3], want) {
		t.Fatal(*calls)
	}
	_, err = run(`{"action":"scroll","x":1000,"y":10,"direction":"down","amount":2,"wait_ms":0}`)
	must(t, err)
	if len(*calls) != 4 || (*calls)[2] != "swaymsg -- seat - cursor press button5" {
		t.Fatal(*calls)
	}
	_, err = run(`{"action":"drag","x":700,"y":0,"to_x":1000,"to_y":0,"wait_ms":0}`)
	must(t, err)
	if (*calls)[1] != "swaymsg -- seat - cursor press button1" || (*calls)[len(*calls)-2] != "swaymsg -- seat - cursor release button1" {
		t.Fatal(*calls)
	}
	_, err = run(`{"action":"type","text":"it's \"ok\"","wait_ms":0}`)
	must(t, err)
	if want := []string{
		`swaymsg -- input 9011:26214:ydotoold_virtual_device xkb_layout us`,
		`swaymsg -- input 9011:26214:ydotoold_virtual_device xkb_variant ""`,
		`ydotool type --key-delay=5 --key-hold=5 --file=- <it's "ok"`,
	}; !slices.Equal((*calls)[:3], want) {
		t.Fatal(*calls)
	}
	_, err = run(`{"action":"type","text":"ação","wait_ms":0}`)
	must(t, err)
	if (*calls)[0] != "wtype - <ação" {
		t.Fatal(*calls)
	}
	_, err = run(`{"action":"key","key":"Ctrl+L","wait_ms":0}`)
	must(t, err)
	if (*calls)[2] != "ydotool key 29:1 38:1 38:0 29:0" {
		t.Fatal(*calls)
	}
	// The window that runs Spore gets no input.
	for _, arguments := range []string{
		`{"action":"click","x":10,"y":10}`,
		`{"action":"drag","x":1000,"y":0,"to_x":10,"to_y":10}`,
	} {
		if _, err := run(arguments); err == nil || !strings.Contains(err.Error(), "runs Spore") || len(*calls) != 0 {
			t.Fatal(arguments, *calls, err)
		}
	}
	*ownFocus = true
	for _, arguments := range []string{`{"action":"type","text":"y"}`, `{"action":"key","key":"enter"}`} {
		if _, err := run(arguments); err == nil || !strings.Contains(err.Error(), "runs Spore") || len(*calls) != 0 {
			t.Fatal(arguments, *calls, err)
		}
	}
	_, err = run(`{"action":"key","key":"super+9","wait_ms":0}`)
	must(t, err)
	for _, arguments := range []string{
		`{"action":"click","x":1366,"y":0}`, `{"action":"click","x":-1,"y":0}`, `{"action":"click","y":0}`,
		`{"action":"scroll","x":1000,"y":0}`, `{"action":"key","key":"hyper"}`, `{"action":"type","text":""}`,
		`{"action":"screenshot","output":"HDMI-1"}`, `{"action":"wait","wait_ms":10001}`, `{"action":"open"}`,
	} {
		if _, err := run(arguments); err == nil {
			t.Error(arguments)
		}
	}
	// A new session does not see the screen.
	tool.Reset()
	if _, ok := tool.Screen(); ok {
		t.Fatal("the screen stays after a reset")
	}
	if shown := protocol.ToolInput("computer_use", []byte(`{"action":"type","text":"secret-word"}`)); strings.Contains(shown, "secret-word") {
		t.Fatal(shown)
	}
}
