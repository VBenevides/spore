package tui

import (
	"fmt"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

// Output that arrives must not move a reader who scrolled back.
func TestScrolledReaderStaysWhileOutputArrives(t *testing.T) {
	a, _ := testApp(t)
	a.state.Busy = true
	a.state.View.Apply("t", protocol.TurnStartedEvent{})
	lines := func(from, to int) (text strings.Builder) {
		for i := from; i < to; i++ {
			fmt.Fprintf(&text, "line-%03d\n\n", i)
		}
		return text
	}
	add := func(from, to int) {
		text := lines(from, to)
		a.state.View.Apply("t", protocol.TextDeltaEvent{Text: text.String()})
	}
	top := func() string {
		screen := a.text()
		at := strings.Index(screen, "line-")
		if at < 0 {
			t.Fatal(screen)
		}
		return screen[at : at+len("line-000")]
	}
	add(0, 60)
	top()
	a.state.ScrollUp(20)
	before := top()
	for i := 60; i < 90; i += 10 {
		add(i, i+10)
		if got := top(); got != before {
			t.Fatalf("the view moved from %s to %s", before, got)
		}
	}
	// On the last line, the view follows the output again.
	a.state.ScrollPageBottom()
	add(90, 100)
	if screen := a.text(); !strings.Contains(screen, "line-099") {
		t.Fatal(screen)
	}
}

// A long turn drops old entries from the view, but not under a reader.
func TestScrolledReaderStaysPastTheEntryWindow(t *testing.T) {
	a, _ := testApp(t)
	a.state.Busy = true
	count := 0
	add := func(more int) {
		for range more {
			a.state.View.Push("error", fmt.Sprintf("card-%03d\nbody", count))
			count++
		}
	}
	top := func() string {
		screen := a.text()
		at := strings.Index(screen, "card-")
		if at < 0 {
			t.Fatal(screen)
		}
		return screen[at : at+len("card-000")]
	}
	add(TranscriptWindow + 12)
	top()
	a.state.ScrollUp(20)
	before := top()
	for range 4 {
		add(5)
		if got := top(); got != before {
			t.Fatalf("the view moved from %s to %s", before, got)
		}
	}
}
