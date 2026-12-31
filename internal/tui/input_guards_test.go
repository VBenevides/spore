package tui

import (
	"math"
	"testing"
)

func TestQuitGuard(t *testing.T) {
	var g QuitGuard
	a := g.Press(0)
	if a.Quit || a.Presses != 1 || a.Remaining != 2 || a.Note() != "Ctrl+C 1/3 · press 2 more to quit" {
		t.Fatal(a)
	}
	if a = g.Press(QuitWindowMS); a.Quit || a.Presses != 2 {
		t.Fatal(a)
	}
	if a = g.Press(QuitWindowMS); !a.Quit || a.Note() != "" || g.Presses() != 0 {
		t.Fatal(a)
	}
	g.Press(0)
	if a = g.Press(QuitWindowMS + 1); a.Presses != 1 {
		t.Fatal(a)
	}
	g.Reset()
	if g.Presses() != 0 {
		t.Fatal(g)
	}
	g.Press(math.MaxUint64)
	if a = g.Press(0); a.Presses != 2 {
		t.Fatal("clock underflow", a)
	}
}
func TestCancelGuard(t *testing.T) {
	var g CancelGuard
	a, b, empty := "a", "b", ""
	if g.Press(0, &a) || !g.Press(CancelWindowMS, &a) {
		t.Fatal("boundary did not cancel")
	}
	if g.Press(0, &a) || g.Press(1, &b) || !g.Press(2, &b) {
		t.Fatal("turn identity lost")
	}
	if g.Press(0, nil) || g.Press(1, &empty) || !g.Press(2, &empty) {
		t.Fatal("absent identity confused with empty id")
	}
	if g.Press(0, &a) || g.Press(CancelWindowMS+1, &a) {
		t.Fatal("expired arm cancelled")
	}
	g.Reset()
	if g.Press(0, &a) {
		t.Fatal("reset retained arm")
	}
	g.Reset()
	if g.Press(math.MaxUint64, nil) || !g.Press(0, nil) {
		t.Fatal("clock underflow")
	}
}
