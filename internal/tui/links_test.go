package tui

import (
	"slices"
	"testing"
)

func TestLinkBounds(t *testing.T) {
	for _, item := range []struct {
		after       string
		label, dest int
		ok          bool
	}{
		{"a](b) tail", 1, 1, true},
		{"r [2]](report (2).md)", 5, 13, true},
		{`a\]](x\))`, 3, 3, true},
		{"界](界)", 3, 3, true},
		{"a] (b)", 0, 0, false},
		{"a](b", 0, 0, false},
		{"a", 0, 0, false},
		{"a]", 0, 0, false},
	} {
		label, dest, ok := linkBounds(item.after)
		if label != item.label || dest != item.dest || ok != item.ok {
			t.Fatal(item.after, label, dest, ok)
		}
	}
}

func TestLinkDestination(t *testing.T) {
	for _, item := range [][2]string{
		{"https://example.com/a/../b", "https://example.com/a/../b"},
		{"mailto:a@b", "mailto:a@b"},
		{"#part", "#part"},
		{"", ""},
		{" <src/./a.go> ", "/work/src/a.go"},
		{"../x.md#top", "/x.md#top"},
		{"../../../x", "/x"},
		{"/etc//hosts/", "/etc/hosts"},
		{"1:2", "/work/1:2"},
		{":2", "/work/:2"},
	} {
		if got := linkDestination(item[0], "/work"); got != item[1] {
			t.Fatal(item[0], got, item[1])
		}
	}
}

func TestWrappedLinksKeepWideCellRanges(t *testing.T) {
	hits := wrappedLinks("x界界 y界界", []InlineLink{{"界界", "copy-target"}}, 5, 7)
	want := []RenderedLink{{7, 3, 4, "copy-target"}, {8, 4, 2, "copy-target"}, {9, 2, 2, "copy-target"}}
	if !slices.Equal(hits, want) {
		t.Fatal(hits)
	}
	if hits := wrappedLinks("abc", []InlineLink{{"", "x"}}, 0, 0); len(hits) != 0 {
		t.Fatal(hits)
	}
}

func TestLinkTargetOnlyInVisibleCells(t *testing.T) {
	state := &ClientState{LinkHits: []LinkHit{{Rect{2, 3, 4, 1}, "target"}}}
	for _, item := range []struct {
		column, row int
		ok          bool
	}{{2, 3, true}, {5, 3, true}, {6, 3, false}, {1, 3, false}, {2, 4, false}} {
		if _, ok := state.LinkTargetAt(item.column, item.row); ok != item.ok {
			t.Fatal(item)
		}
	}
}
