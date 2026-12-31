//go:build manual

// Key-to-frame latency of composer typing. Run it with:
// go test -tags manual -run TypingLatency -v ./internal/tui
package tui

import (
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/gdamore/tcell/v2"
)

func TestTypingLatency(t *testing.T) {
	for name, text := range map[string]string{"words": strings.Repeat("word ", 12000), "unbroken": strings.Repeat("x", 60000)} {
		a, _ := testApp(t)
		a.canvas.Screen.(tcell.SimulationScreen).SetSize(120, 40)
		// Typed input, because a long paste becomes a short marker.
		typeEditor(a.editor, text)
		var samples []time.Duration
		for i := range 35 {
			a.editor.Backspace()
			started := time.Now()
			a.typeText(string(rune('a' + i%2)))
			a.draw()
			if i >= 5 {
				samples = append(samples, time.Since(started))
			}
		}
		slices.Sort(samples)
		p95 := samples[(len(samples)*95+99)/100-1]
		t.Logf("composer_typing %s p50=%s p95=%s", name, samples[len(samples)/2], p95)
		if p95 > 32*time.Millisecond {
			t.Error(name, "p95 exceeds 32 ms:", p95)
		}
	}
}
