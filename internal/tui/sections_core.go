package tui

import (
	"fmt"
	"math/bits"
	"strings"
)

const MaxBlockOverrides = 256

// Section kinds are protocol display roles, never inferred from text.
const (
	KindUser      = "user"
	KindAssistant = "assistant"
	KindTool      = "tool"
	KindError     = "error"
	KindSkill     = "skill"
	KindThinking  = "thinking"
	KindNotice    = "notice"
	KindTimer     = "timer"
	KindExec      = "exec"
	KindCommand   = "command"
	KindJob       = "job"
)

// Block is one rendered section with a stable identity.
type Block struct {
	Section Section
	ID      string
	Content uint64
}

type BlockHit struct {
	ID       string
	Rect     Rect
	Expanded bool
}

// Blocks owns per-block collapse overrides and pointer header hit targets.
// The global interface.tool_details preference is the default.
type Blocks struct {
	overrides []blockOverride
	hits      []BlockHit
	focused   string
	cache     renderCache
	images    *imageStore
}
type blockOverride struct {
	id       string
	expanded bool
}

func (b *Blocks) Expanded(id string, fallback bool) bool {
	for i := len(b.overrides) - 1; i >= 0; i-- {
		if b.overrides[i].id == id {
			return b.overrides[i].expanded
		}
	}
	return fallback
}
func (b *Blocks) Toggle(id string, fallback bool) bool {
	next := !b.Expanded(id, fallback)
	for i := range b.overrides {
		if b.overrides[i].id == id {
			b.overrides[i].expanded = next
			return next
		}
	}
	b.overrides = append(b.overrides, blockOverride{id: id, expanded: next})
	if len(b.overrides) > MaxBlockOverrides {
		b.overrides = b.overrides[len(b.overrides)-MaxBlockOverrides:]
	}
	return next
}
func (b *Blocks) ClearOverrides() { b.overrides = nil }
func (b *Blocks) Overrides() int  { return len(b.overrides) }

func (b *Blocks) SetHits(hits []BlockHit) { b.hits = append([]BlockHit(nil), hits...) }
func (b *Blocks) Hits() []BlockHit        { return append([]BlockHit(nil), b.hits...) }
func (b *Blocks) Focus(id string)         { b.focused = id }
func (b *Blocks) Focused() (string, bool) { return b.focused, b.focused != "" }
func (b *Blocks) ClearFocus()             { b.focused = "" }

func (b *Blocks) HitAt(column, row int) *BlockHit {
	for i := len(b.hits) - 1; i >= 0; i-- {
		hit := b.hits[i]
		r := hit.Rect
		if column >= r.X && column < r.X+max(0, r.Width) && row >= r.Y && row < r.Y+max(0, r.Height) {
			copy := hit
			return &copy
		}
	}
	return nil
}
func (b *Blocks) FocusAt(column, row int) *string {
	hit := b.HitAt(column, row)
	if hit == nil {
		return nil
	}
	b.Focus(hit.ID)
	id := hit.ID
	return &id
}
func (b *Blocks) ToggleAt(column, row int, fallback bool) *bool {
	hit := b.HitAt(column, row)
	if hit == nil {
		return nil
	}
	b.Focus(hit.ID)
	next := b.Toggle(hit.ID, fallback)
	return &next
}

func sectionKindTag(kind string) byte {
	switch kind {
	case KindUser:
		return 0
	case KindAssistant:
		return 1
	case KindTool:
		return 2
	case KindError:
		return 3
	case KindSkill:
		return 4
	case KindThinking:
		return 5
	case KindNotice:
		return 6
	case KindTimer:
		return 7
	case KindExec:
		return 8
	case KindCommand:
		return 9
	case KindJob:
		return 10
	}
	return 0
}
func fnvFeed(hash *uint64, byte byte) {
	*hash ^= uint64(byte)
	*hash *= 0x00000100000001b3
}
func littleBytes(n uint64, emit func(byte)) {
	for range 8 {
		emit(byte(n))
		n >>= 8
	}
}

// Fingerprint derives a bounded identity from the kind, first 512 bytes and
// full text length, so re-renders do not retain another body copy.
func Fingerprint(section Section) string {
	var hash uint64 = 0xcbf29ce484222325
	fnvFeed(&hash, sectionKindTag(section.Kind))
	limit := min(len(section.Text), 512)
	for i := 0; i < limit; i++ {
		fnvFeed(&hash, section.Text[i])
	}
	littleBytes(uint64(len(section.Text)), func(b byte) { fnvFeed(&hash, b) })
	littleBytes(uint64(len([]rune(section.Text))), func(b byte) { fnvFeed(&hash, b) })
	return fmt.Sprintf("fp:%016x", hash)
}

// UniqueID disambiguates identical sections while keeping the first occurrence
// stable.
func UniqueID(base string, seen map[string]int) string {
	count := seen[base]
	id := base
	if count != 0 {
		id = fmt.Sprintf("%s:%d", base, count)
	}
	seen[base] = count + 1
	return id
}

func ContentHash(section Section) uint64 {
	var hash uint64 = 0xcbf29ce484222325
	hash = hash*0x00000100000001b3 ^ uint64(sectionKindTag(section.Kind))
	for i := 0; i < len(section.Text); i++ {
		fnvFeed(&hash, section.Text[i])
	}
	for _, image := range section.Images {
		for i := 0; i < len(image); i++ {
			fnvFeed(&hash, image[i])
		}
	}
	return hash
}

// SectionsToBlocks attaches stable fingerprints and filters empty non-timer
// sections. Callers with a server event id substitute it before rendering.
func SectionsToBlocks(sections []Section) []Block {
	seen := map[string]int{}
	var blocks []Block
	for _, section := range sections {
		if section.Kind != KindTimer && strings.TrimSpace(section.Text) == "" {
			continue
		}
		blocks = append(blocks, Block{
			Section: section,
			ID:      UniqueID(Fingerprint(section), seen),
			Content: ContentHash(section),
		})
	}
	return blocks
}

func CollapseMarker(ascii bool) string {
	if ascii {
		return "..."
	}
	return "…"
}
func CollapsedHint(ascii bool) string {
	if ascii {
		return "... retained details: click header / Ctrl+O focused / Ctrl+Shift+O last"
	}
	return "… retained details · click header · Ctrl+O focused · Ctrl+Shift+O last"
}

var _ = bits.OnesCount
