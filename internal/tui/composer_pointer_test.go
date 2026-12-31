package tui

import (
	"strings"
	"testing"
)

func TestComposerPointerHiddenPrefixesAndExtremeCells(t *testing.T) {
	var e Editor
	typeEditor(&e, strings.Repeat("\x1b", EditCapacity))
	e.PlaceCaret(5, 30, 80)
	if e.Cursor() != 0 {
		t.Fatal("hidden controls changed pointer geometry", e.Cursor())
	}
	e.Clear()
	typeEditor(&e, "a\t界\nabc")
	maxInt := int(^uint(0) >> 1)
	e.PlaceCaret(maxInt, maxInt, maxInt)
	if e.Cursor() != len(e.buffer) {
		t.Fatal(e.Cursor())
	}
	e.PlaceCaret(-1, -1, 0)
	if e.Cursor() != 0 {
		t.Fatal(e.Cursor())
	}
}
