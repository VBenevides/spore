package tui

import (
	"strings"
	"testing"
	"time"
)

func TestBackgroundPanicKeepsTheClient(t *testing.T) {
	a, _ := testApp(t)
	a.posted = make(chan func(), 1)
	a.later(func() func() { panic("boom") })
	(<-a.posted)()
	a.draw()
	if !strings.Contains(a.text(), "A background task failed.") {
		t.Fatal(a.text())
	}

	latest := NewLatest(func(input int) int {
		if input == 1 {
			panic("boom")
		}
		return input
	})
	for input := 1; input <= 2; input++ {
		deadline := time.Now().Add(5 * time.Second)
		for {
			latest.Update(input, time.Minute, time.Now())
			if latest.cached != nil && latest.cached.key == input {
				break
			}
			if time.Now().After(deadline) {
				t.Fatal("no result", input)
			}
			time.Sleep(time.Millisecond)
		}
	}
}
