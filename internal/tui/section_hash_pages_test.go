package tui

import (
	"reflect"
	"testing"
)

func TestSectionHashPageBlocksMatchUncachedProjection(t *testing.T) {
	state := &ClientState{Pages: NewPager()}
	text := "page"
	state.Pages.Text = &text
	sections := []Section{{Kind: KindUser, Text: "界 e\u0301 👩‍💻\t\x1b[31m"}, {Kind: KindAssistant, Text: "answer", Images: []string{"image.png"}}, {Kind: KindAssistant, Text: "answer"}, {Kind: KindNotice, Text: " "}, {Kind: KindTimer, Text: ""}}
	state.Pages.Sections = sections
	expected := SectionsToBlocks(sections)
	for range 3 {
		if got := state.buildSectionBlocks(); !reflect.DeepEqual(got, expected) {
			t.Fatal("page hash cache changed projection")
		}
	}
	state.Pages.Sections[1].Text = "change"
	if got := state.buildSectionBlocks(); !reflect.DeepEqual(got, SectionsToBlocks(state.Pages.Sections)) {
		t.Fatal("page replacement stayed stale")
	}
	state.Submitted("new prompt", nil)
	if state.sectionHashes.bytes != 0 || len(state.sectionHashes.entries) != 0 {
		t.Fatal("new submission retains old keys")
	}
}
