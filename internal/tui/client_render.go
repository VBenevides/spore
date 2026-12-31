package tui

import (
	"slices"
	"strings"
)

const TranscriptWindow = 128

// pageSelected reports whether a durable page replaces the live transcript.
func (s *ClientState) pageSelected() bool {
	p := s.pager()
	return p.Text != nil && (!p.FollowLatest || !s.Busy)
}

func (s *ClientState) transcriptWindowSize() int {
	return max(s.transcriptWindow, TranscriptWindow)
}

// BuildSectionBlocks turns the visible transcript into stable blocks. The
// bounded viewing window keeps older entries reachable through scrolling.
func (s *ClientState) buildSectionBlocks() []Block {
	seen := map[string]int{}
	var blocks []Block
	if s.pageSelected() {
		p := s.pager()
		var sections []Section
		if len(p.Sections) == 0 {
			text := ""
			if p.Text != nil {
				text = *p.Text
			}
			sections = []Section{{Kind: KindNotice, Text: text}}
		} else {
			sections = slices.Clone(p.Sections)
		}
		sections = append(sections, p.LiveSections()...)
		pageSeen := map[string]int{}
		for _, section := range sections {
			if section.Kind != KindTimer && strings.TrimSpace(section.Text) == "" {
				continue
			}
			identity, content := s.sectionHashes.hashes(len(blocks), section, true)
			blocks = append(blocks, Block{Section: section, ID: UniqueID(identity, pageSeen), Content: content})
		}
		s.sectionHashes.trim(len(blocks))
		InsertExecs(&blocks, s.viewExecs(), seen)
		s.InsertCommandBlocks(&blocks, seen)
		return blocks
	}
	entries := s.View.Entries
	window := s.transcriptWindowSize()
	start := 0
	for i := len(entries) - 1; i >= 0; i-- {
		if entries[i].Role == "user" {
			start = i
			break
		}
	}
	start = max(start, len(entries)-window)
	// A reader who scrolled back keeps the first entry. Otherwise new entries
	// push the old ones out, and the rows move.
	if s.TranscriptScroll > 0 {
		start = min(start, s.transcriptStart)
	}
	s.transcriptStart = start
	for _, entry := range entries[start:] {
		if entry.Role == "command" {
			continue
		}
		kind := KindAssistant
		switch entry.Role {
		case "user", "steering":
			kind = KindUser
		case "tool":
			kind = KindTool
		case "exec":
			kind = KindExec
		case "error":
			kind = KindError
		case "skill":
			kind = KindSkill
		case "thinking":
			kind = KindThinking
		case "timer":
			kind = KindTimer
		case "command":
			kind = KindCommand
		case "job":
			kind = KindJob
		}
		text := s.View.EntryText(entry)
		section := Section{Kind: kind, Text: text, Images: slices.Clone(entry.Images)}
		base, content := s.sectionHashes.hashes(len(blocks), section, entry.ToolID == "")
		if entry.ToolID != "" {
			base = "tool:" + truncateRunes(entry.ToolID, 128)
		}
		blocks = append(blocks, Block{Content: content, Section: section, ID: UniqueID(base, seen)})
	}
	s.sectionHashes.trim(len(blocks))
	InsertExecs(&blocks, s.viewExecs(), seen)
	s.InsertCommandBlocks(&blocks, seen)
	return blocks
}

func (s *ClientState) sectionBlocks() []Block {
	return s.buildSectionBlocks()
}

func (s *ClientState) Sections() []Section {
	blocks := s.sectionBlocks()
	sections := make([]Section, len(blocks))
	for i, block := range blocks {
		sections[i] = block.Section
	}
	return sections
}

func roleName(kind string) string {
	switch kind {
	case KindUser:
		return "user"
	case KindAssistant:
		return "assistant"
	case KindTool:
		return "tool"
	case KindError:
		return "error"
	case KindSkill:
		return "skill"
	case KindThinking:
		return "thinking"
	case KindNotice:
		return "notice"
	case KindTimer:
		return "timer"
	case KindExec:
		return "exec"
	case KindCommand:
		return "command"
	case KindJob:
		return "job"
	}
	return "assistant"
}

// Display is the plain-text projection of the view on screen.
func (s *ClientState) Display() string {
	var text strings.Builder
	for _, block := range s.sectionBlocks() {
		text.WriteString("\n### ")
		text.WriteString(roleName(block.Section.Kind))
		text.WriteByte('\n')
		text.WriteString(block.Section.Text)
		text.WriteByte('\n')
	}
	return Sanitize(text.String())
}
