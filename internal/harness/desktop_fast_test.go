package harness

import (
	"context"
	"encoding/json/v2"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestComputerUseActionSpecificDelays(t *testing.T) {
	for _, test := range []struct {
		input string
		want  int
	}{
		{`{"action":"focus"}`, 150},
		{`{"action":"type"}`, 150},
		{`{"action":"move"}`, 150},
		{`{"action":"key","key":"CTRL+A"}`, 150},
		{`{"action":"key","key":"ctrl+l"}`, 150},
		{`{"action":"key","key":"enter"}`, 700},
		{`{"action":"key","key":"alt+left"}`, 700},
		{`{"action":"key","key":"ctrl+r"}`, 700},
		{`{"action":"click"}`, 700},
		{`{"action":"scroll"}`, 700},
		{`{"action":"fill_submit"}`, 700},
		{`{"action":"wait"}`, 700},
		{`{"action":"type","wait_ms":0}`, 0},
		{`{"action":"click","wait_ms":0}`, 0},
		{`{"action":"type","wait_ms":123}`, 123},
		{`{"action":"type","wait_ms":null}`, 150},
		{`{"action":"screenshot","wait_ms":123}`, 0},
		{`{"action":"windows"}`, 0},
		{`{"action":"elements"}`, 0},
	} {
		t.Run(test.input, func(t *testing.T) {
			var a computerArguments
			must(t, protocol.Decode([]byte(test.input), &a))
			if got := computerDelay(a); got != test.want {
				t.Fatalf("delay = %d ms, want %d", got, test.want)
			}
		})
	}
	tool, _, _ := fakeDesktop(t)
	var delays []time.Duration
	tool.pause = func(_ context.Context, delay time.Duration) error {
		delays = append(delays, delay)
		return nil
	}
	for _, input := range []string{
		`{"action":"type","text":"search"}`,
		`{"action":"key","key":"enter"}`,
		`{"action":"type","text":"search","wait_ms":0}`,
		`{"action":"wait","wait_ms":123}`,
	} {
		_, err := tool.Execute(t.Context(), []byte(input), nil)
		must(t, err)
	}
	if want := []time.Duration{150 * time.Millisecond, 700 * time.Millisecond, 123 * time.Millisecond}; !slices.Equal(delays, want) {
		t.Fatal(delays)
	}
}

func TestComputerUseFillSubmit(t *testing.T) {
	tool, calls, _ := fakeDesktop(t)
	var delays []time.Duration
	tool.pause = func(_ context.Context, delay time.Duration) error {
		delays = append(delays, delay)
		return nil
	}
	_, err := tool.Execute(t.Context(), []byte(`{"action":"screenshot"}`), nil)
	must(t, err)
	*calls = nil
	result, err := tool.Execute(t.Context(), []byte(`{"action":"fill_submit","x":1000,"y":0,"text":"Qwen4 35b benchmarks"}`), nil)
	must(t, err)
	var inputs []string
	shots := 0
	for _, call := range *calls {
		if strings.HasPrefix(call, "grim ") {
			shots++
		}
		if strings.HasPrefix(call, "swaymsg -- seat ") || strings.HasPrefix(call, "ydotool ") {
			inputs = append(inputs, call)
		}
	}
	want := []string{
		"swaymsg -- seat - cursor set 3326 0",
		"swaymsg -- seat - cursor press button1",
		"swaymsg -- seat - cursor release button1",
		"ydotool key 29:1 30:1 30:0 29:0",
		"ydotool type --key-delay=5 --key-hold=5 --file=- <Qwen4 35b benchmarks",
		"ydotool key 28:1 28:0",
	}
	if !slices.Equal(inputs, want) || shots != 1 || !strings.HasPrefix((*calls)[len(*calls)-1], "grim ") {
		t.Fatal(*calls)
	}
	if want := []time.Duration{150 * time.Millisecond, 150 * time.Millisecond, 700 * time.Millisecond}; !slices.Equal(delays, want) {
		t.Fatal(delays)
	}
	if _, ok := tool.Screen(); !ok || len(protocol.ScreenshotPreview("computer_use", result)) != 1 {
		t.Fatal("missing final screenshot", result)
	}
	if shown := protocol.ToolInput("computer_use", []byte(`{"action":"fill_submit","text":"secret-word"}`)); strings.Contains(shown, "secret-word") {
		t.Fatal(shown)
	}
	// Explicit zero skips only the final delay, not input-delivery waits.
	delays = nil
	_, err = tool.Execute(t.Context(), []byte(`{"action":"fill_submit","x":1000,"y":0,"text":"ação","wait_ms":0}`), nil)
	must(t, err)
	if !slices.Equal(delays, []time.Duration{150 * time.Millisecond, 150 * time.Millisecond}) || !slices.Contains(*calls, "wtype - <ação") {
		t.Fatal(delays, *calls)
	}
}

func TestComputerUseFillSubmitPreflight(t *testing.T) {
	tool, calls, _ := fakeDesktop(t)
	valid := `{"action":"fill_submit","x":1000,"y":0,"text":"search"}`
	if _, err := tool.Execute(t.Context(), []byte(valid), nil); err == nil || !strings.Contains(err.Error(), "screenshot first") || len(*calls) != 0 {
		t.Fatal(err, *calls)
	}
	_, err := tool.Execute(t.Context(), []byte(`{"action":"screenshot"}`), nil)
	must(t, err)
	for _, input := range []string{
		`{"action":"fill_submit","x":1000,"y":0}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":""}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"line\nenter"}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"line\renter"}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"field\tnext"}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"\u0000"}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"` + strings.Repeat("x", 4097) + `"}`,
		`{"action":"fill_submit","x":1000,"text":"search"}`,
		`{"action":"fill_submit","y":0,"text":"search"}`,
		`{"action":"fill_submit","x":-1,"y":0,"text":"search"}`,
		`{"action":"fill_submit","x":1366,"y":0,"text":"search"}`,
		`{"action":"fill_submit","x":1000,"y":0,"ref":"e1","text":"search"}`,
		`{"action":"fill_submit","x":10,"y":0,"text":"search"}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"search","wait_ms":-1}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"search","wait_ms":10001}`,
		`{"action":"fill_submit","x":1000,"y":0,"text":"search","retry_elements":true}`,
	} {
		*calls = nil
		if _, err := tool.Execute(t.Context(), []byte(input), nil); err == nil || len(*calls) != 0 {
			t.Errorf("%s: %v; calls: %v", input, err, *calls)
		}
	}
	tool.own = map[int]bool{999: true}
	*calls = nil
	if _, err := tool.Execute(t.Context(), []byte(valid), nil); err == nil || !strings.Contains(err.Error(), "cannot find the window") || len(*calls) != 0 {
		t.Fatal(err, *calls)
	}
}

func TestComputerUseFillSubmitStopsOnChanges(t *testing.T) {
	for _, mode := range []string{"spore-focus", "other-focus", "cancel", "type-failure"} {
		t.Run(mode, func(t *testing.T) {
			tool, calls, ownFocus := fakeDesktop(t)
			_, err := tool.Execute(t.Context(), []byte(`{"action":"screenshot"}`), nil)
			must(t, err)
			*calls = nil
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			pauses := 0
			tool.pause = func(context.Context, time.Duration) error {
				pauses++
				if mode == "cancel" {
					cancel()
					return computerPause(ctx, 0)
				}
				if mode == "spore-focus" && pauses == 2 {
					*ownFocus = true
				}
				return nil
			}
			desktop := tool.run
			tool.run = func(ctx context.Context, stdin, program string, args ...string) ([]byte, error) {
				if mode == "type-failure" && program == "ydotool" && args[0] == "type" {
					return nil, errors.New("input failed")
				}
				data, err := desktop(ctx, stdin, program, args...)
				if mode == "other-focus" && pauses >= 2 && strings.HasSuffix(strings.Join(args, " "), "get_tree") {
					data = []byte(strings.ReplaceAll(string(data), `"pid":200`, `"pid":300`))
				}
				return data, err
			}
			_, err = tool.Execute(ctx, []byte(`{"action":"fill_submit","x":1000,"y":0,"text":"search","wait_ms":0}`), nil)
			if err == nil || slices.Contains(*calls, "ydotool key 28:1 28:0") {
				t.Fatal("continued after failure or focus change", err, *calls)
			}
			if mode == "cancel" && slices.Contains(*calls, "ydotool key 29:1 30:1 30:0 29:0") {
				t.Fatal("sent keys after cancellation", *calls)
			}
		})
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if err := computerPause(ctx, time.Second); err == nil {
		t.Fatal("ignored cancellation")
	}
}

func TestComputerUseCachesUnavailableElements(t *testing.T) {
	tool, _, _ := fakeDesktop(t)
	desktop := tool.run
	tree, reply := fakeWindows, `{"error":"this window exposes no elements","code":"no_elements"}`
	requests := 0
	tool.run = func(ctx context.Context, stdin, program string, args ...string) ([]byte, error) {
		if program == "python3" {
			requests++
			return []byte(reply), nil
		}
		if strings.HasSuffix(strings.Join(args, " "), "get_tree") {
			return []byte(tree), nil
		}
		return desktop(ctx, stdin, program, args...)
	}
	probe := func(input string, wantRequests int) {
		t.Helper()
		if _, err := tool.Execute(t.Context(), []byte(input), nil); err == nil || !strings.Contains(err.Error(), "no elements") || requests != wantRequests {
			t.Fatal(err, requests, wantRequests)
		}
	}
	probe(`{"action":"elements","window":"w20"}`, 1)
	probe(`{"action":"elements","window":"w20","retry_elements":false}`, 1)
	tree = strings.Replace(tree, `"Notes"`, `"New page"`, 1)
	probe(`{"action":"elements","window":"w20"}`, 1)
	result, err := tool.Execute(t.Context(), []byte(`{"action":"windows"}`), nil)
	must(t, err)
	for _, want := range []string{`"coordinate_windows":["w20"]`, `"focused_window_id":"w20"`, "no accessible elements; use coordinates"} {
		if !strings.Contains(result, want) {
			t.Fatal(result)
		}
	}
	// A retry clears the negative result, and preserves normal selector use.
	reply = `{"elements":[{"path":[0],"role":"text","name":"Search","editable":true}]}`
	result, err = tool.Execute(t.Context(), []byte(`{"action":"elements","window":"w20","retry_elements":true}`), nil)
	must(t, err)
	if requests != 2 || len(tool.noElements) != 0 || !strings.Contains(result, "Search") {
		t.Fatal(requests, tool.noElements, result)
	}
	// A new process using the same window ID is probed again.
	tool.noElements = map[int]int{20: 200}
	tree = strings.Replace(tree, `"pid":200`, `"pid":300`, 1)
	_, err = tool.Execute(t.Context(), []byte(`{"action":"elements","window":"w20"}`), nil)
	must(t, err)
	if requests != 3 || len(tool.noElements) != 0 {
		t.Fatal(requests, tool.noElements)
	}
	tool.noElements = map[int]int{20: 300}
	tool.coordinateWindows(swayNode{})
	if len(tool.noElements) != 0 {
		t.Fatal("closed window kept in cache")
	}
	tool.noElements = map[int]int{10: 100}
	if _, err := tool.Execute(t.Context(), []byte(`{"action":"elements","window":"w10"}`), nil); err == nil || !strings.Contains(err.Error(), "runs Spore") || requests != 3 {
		t.Fatal("cache bypassed Spore guard", err, requests)
	}
	tool.Reset()
	if tool.noElements != nil {
		t.Fatal("cache crossed session reset")
	}
}

func TestComputerUseDoesNotCacheTransientElementFailures(t *testing.T) {
	for _, reply := range []string{`{"error":"accessibility failed: timeout"}`, `{"error":"element selectors need python-gobject and at-spi2-core"}`, `{"error":"cannot tell the windows apart"}`, `not json`} {
		t.Run(reply, func(t *testing.T) {
			tool, _, _ := fakeDesktop(t)
			desktop := tool.run
			requests := 0
			tool.run = func(ctx context.Context, stdin, program string, args ...string) ([]byte, error) {
				if program == "python3" {
					requests++
					return []byte(reply), nil
				}
				if strings.HasSuffix(strings.Join(args, " "), "get_tree") {
					return []byte(fakeWindows), nil
				}
				return desktop(ctx, stdin, program, args...)
			}
			for range 2 {
				if _, err := tool.Execute(t.Context(), []byte(`{"action":"elements","window":"w20"}`), nil); err == nil {
					t.Fatal("accepted bad helper reply")
				}
			}
			if requests != 2 || len(tool.noElements) != 0 {
				t.Fatal(requests, tool.noElements)
			}
		})
	}
}

func TestComputerUseSpeedSchemaAndGuidance(t *testing.T) {
	tool, _, _ := fakeDesktop(t)
	definition := tool.Definition()
	var schema struct {
		Properties map[string]struct {
			Enum []string `json:"enum"`
		} `json:"properties"`
	}
	must(t, json.Unmarshal(definition.Parameters, &schema))
	if !slices.Contains(schema.Properties["action"].Enum, "fill_submit") {
		t.Fatal("compound action not advertised")
	}
	if _, ok := schema.Properties["retry_elements"]; !ok {
		t.Fatal("cache retry not advertised")
	}
	for _, want := range []string{"fill_submit", "coordinate_windows", "retry_elements=true", "wait_ms overrides", "Inspect the result before selecting another target"} {
		if !strings.Contains(definition.Description, want) {
			t.Fatal("missing tool guidance", want)
		}
	}
}
