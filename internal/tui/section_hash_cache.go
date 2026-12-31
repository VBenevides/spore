package tui

import "slices"

const (
	maxSectionHashEntries = 128
	maxSectionHashBytes   = 4 * 1024 * 1024
)

type sectionHashEntry struct {
	section  Section
	identity string
	content  uint64
	valid    bool
}

// sectionHashCache belongs to the UI owner. It retains only bounded visible keys.
// It does not cache geometry, images, terminal cells, or authorization decisions.
type sectionHashCache struct {
	entries []sectionHashEntry
	bytes   int
}

func (c *sectionHashCache) trim(count int) {
	count = min(count, len(c.entries))
	for index := count; index < len(c.entries); index++ {
		c.bytes -= len(c.entries[index].section.Text)
		c.entries[index] = sectionHashEntry{}
	}
	c.entries = c.entries[:count]
}

func (c *sectionHashCache) hashes(index int, section Section, identity bool) (string, uint64) {
	computeIdentity := func() string {
		if identity {
			return Fingerprint(section)
		}
		return ""
	}
	if index >= maxSectionHashEntries {
		return computeIdentity(), ContentHash(section)
	}
	for len(c.entries) <= index {
		c.entries = append(c.entries, sectionHashEntry{})
	}
	entry := &c.entries[index]
	if entry.valid && entry.section.Kind == section.Kind && entry.section.Text == section.Text && slices.Equal(entry.section.Images, section.Images) {
		if identity && entry.identity == "" {
			entry.identity = Fingerprint(section)
		}
		return entry.identity, entry.content
	}
	c.bytes -= len(entry.section.Text)
	*entry = sectionHashEntry{}
	fingerprint, content := computeIdentity(), ContentHash(section)
	if len(section.Images) > 8 || len(section.Text) > maxSectionHashBytes-c.bytes {
		return fingerprint, content
	}
	section.Images = slices.Clone(section.Images)
	*entry = sectionHashEntry{section: section, identity: fingerprint, content: content, valid: true}
	c.bytes += len(section.Text)
	return fingerprint, content
}
