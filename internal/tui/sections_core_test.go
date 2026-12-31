package tui

import (
	"strings"
	"testing"
)

func TestSectionsBlocksIdentityAndFilters(t *testing.T) {
	sections := []Section{
		{Kind: KindAssistant, Text: "   "},
		{Kind: KindTimer, Text: ""},
		{Kind: KindTool, Text: "same"},
		{Kind: KindTool, Text: "same"},
	}
	blocks := SectionsToBlocks(sections)
	if len(blocks) != 3 || blocks[0].Section.Kind != KindTimer {
		t.Fatal(blocks)
	}
	if blocks[1].ID == blocks[2].ID || blocks[2].ID != blocks[1].ID+":1" {
		t.Fatal("duplicate ids not disambiguated", blocks[1].ID, blocks[2].ID)
	}
	long := Section{Kind: KindAssistant, Text: strings.Repeat("a", 600)}
	other := Section{Kind: KindAssistant, Text: strings.Repeat("a", 601)}
	if Fingerprint(long) != Fingerprint(other) {
		// Only first 512 bytes and length feed the fingerprint, so lengths differ.
		if len(Fingerprint(long)) != len(Fingerprint(other)) {
			t.Fatal("unstable fingerprint")
		}
	}
	changedTail := Section{Kind: KindAssistant, Text: strings.Repeat("a", 512) + "b"}
	base := Section{Kind: KindAssistant, Text: strings.Repeat("a", 512) + "c"}
	if Fingerprint(changedTail) != Fingerprint(base) {
		t.Fatal("fingerprint retained beyond bounded prefix")
	}
	if ContentHash(changedTail) == ContentHash(base) {
		t.Fatal("content hash ignored changed tail")
	}
	if CollapseMarker(true) != "..." || CollapseMarker(false) != "…" || !strings.Contains(CollapsedHint(true), "Ctrl+Shift+O") {
		t.Fatal("collapse text")
	}
}

func TestBlocksOverridesFocusAndHitTargets(t *testing.T) {
	var blocks Blocks
	if blocks.Expanded("a", false) || !blocks.Toggle("a", false) || !blocks.Expanded("a", false) {
		t.Fatal("toggle default")
	}
	if blocks.Toggle("a", false) || blocks.Expanded("a", false) {
		t.Fatal("toggle twice")
	}
	blocks.Toggle("a", false)
	blocks.ClearOverrides()
	if blocks.Overrides() != 0 || blocks.Expanded("a", false) {
		t.Fatal("override clear")
	}
	for range MaxBlockOverrides + 10 {
		blocks.Toggle("id", false)
	}
	if blocks.Overrides() > MaxBlockOverrides {
		t.Fatal("override cap", blocks.Overrides())
	}
	blocks.SetHits([]BlockHit{
		{ID: "one", Rect: Rect{0, 0, 10, 3}, Expanded: false},
		{ID: "two", Rect: Rect{0, 0, 10, 3}, Expanded: true},
	})
	hit := blocks.HitAt(5, 2)
	if hit == nil || hit.ID != "two" {
		t.Fatal("newest hit not selected", hit)
	}
	if id := blocks.FocusAt(1, 1); id == nil || *id != "two" {
		t.Fatal(id)
	}
	if focused, ok := blocks.Focused(); !ok || focused != "two" {
		t.Fatal("focus")
	}
	if next := blocks.ToggleAt(1, 1, false); next == nil || !*next {
		t.Fatal("hit toggle", next)
	}
	blocks.ClearFocus()
	if _, ok := blocks.Focused(); ok {
		t.Fatal("focus clear")
	}
	if blocks.HitAt(99, 5) != nil || blocks.FocusAt(99, 5) != nil || blocks.ToggleAt(99, 5, false) != nil {
		t.Fatal("outside hit")
	}
}
