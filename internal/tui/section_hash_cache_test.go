package tui

import (
	"strings"
	"testing"
)

func TestSectionHashCacheMatchesFullHashesAndInvalidates(t *testing.T) {
	var cache sectionHashCache
	section := Section{Kind: KindAssistant, Text: strings.Repeat("界 e\u0301 👩‍💻 \t\x1b[31m", 100), Images: []string{"first.png"}}
	check := func() (string, uint64) {
		t.Helper()
		identity, content := cache.hashes(0, section, true)
		if identity != Fingerprint(section) || content != ContentHash(section) {
			t.Fatal("cached hashes differ")
		}
		return identity, content
	}
	check()
	check()
	section.Images[0] = "other.png"
	check()
	section.Kind = KindTool
	check()
	section.Text = strings.Repeat("a", 600) + "tail"
	oldID, oldContent := check()
	section.Text = strings.Repeat("a", 600) + "fail"
	newID, newContent := check()
	if oldID != newID || oldContent == newContent {
		t.Fatal("equal-length tail replacement reused old content")
	}
	cache.trim(0)
	if cache.bytes != 0 || len(cache.entries) != 0 {
		t.Fatal("obsolete keys retained")
	}
}

func TestSectionHashCacheBoundsAndOptionalIdentity(t *testing.T) {
	var cache sectionHashCache
	section := Section{Kind: KindTool, Text: "tool output"}
	identity, content := cache.hashes(0, section, false)
	if identity != "" || content != ContentHash(section) {
		t.Fatal("tool identity computed unnecessarily")
	}
	identity, _ = cache.hashes(0, section, true)
	if identity != Fingerprint(section) {
		t.Fatal("missing lazy identity")
	}
	for index := range maxSectionHashEntries + 20 {
		cache.hashes(index, section, true)
	}
	if len(cache.entries) > maxSectionHashEntries {
		t.Fatal("unbounded entry count")
	}
	cache.trim(0)
	section.Text = strings.Repeat("x", maxSectionHashBytes/2)
	for index := range 4 {
		cache.hashes(index, section, true)
	}
	if cache.bytes > maxSectionHashBytes || cache.entries[2].valid || cache.entries[3].valid {
		t.Fatal("unbounded retained keys")
	}
	cache.trim(0)
	if cache.bytes != 0 {
		t.Fatal("retained bytes after eviction")
	}
}

func TestSectionHashBlocksPreserveDuplicateIDsAndCallerIsolation(t *testing.T) {
	state := &ClientState{}
	state.View.Push("user", "prompt")
	state.View.Push("assistant", "same")
	state.View.Push("assistant", "same")
	state.View.Entries[1].Images = []string{"first.png"}
	first := state.buildSectionBlocks()
	second := state.buildSectionBlocks()
	for index := range first {
		if first[index].ID != second[index].ID || first[index].Content != second[index].Content {
			t.Fatal("warm blocks changed")
		}
	}
	if first[1].ID == first[2].ID {
		t.Fatal("duplicate blocks share identity")
	}
	first[1].Section.Images[0] = "caller.png"
	if got := state.buildSectionBlocks(); got[1].Content != second[1].Content {
		t.Fatal("returned images poisoned cache")
	}
	state.View.Entries = nil
	state.buildSectionBlocks()
	if state.sectionHashes.bytes != 0 || len(state.sectionHashes.entries) != 0 {
		t.Fatal("empty view retains old keys")
	}
}

func BenchmarkSectionBlocksUnchanged(b *testing.B) {
	state := &ClientState{}
	state.View.Push("user", "prompt")
	for range 80 {
		state.View.Push("assistant", strings.Repeat("界 e\u0301 👩‍💻 \t\n", 1000))
	}
	state.buildSectionBlocks()
	b.ReportAllocs()
	for b.Loop() {
		if len(state.buildSectionBlocks()) != 81 {
			b.Fatal("blocks changed")
		}
	}
}
