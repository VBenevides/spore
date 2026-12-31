package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"path/filepath"
	"strings"
	"time"
)

const (
	MaxCommandOutputBytes   = 1024 * 1024
	MaxCommandOutputBlocks  = 128
	MaxCommandOutputText    = 64 * 1024
	MaxCommandOutputCommand = 16 * 1024
)

type SavedPage struct {
	Session *string
	Index   int
}
type SavedCommandBlock struct {
	Text       string
	Command    *string
	Page       *SavedPage
	Submission uint64
	Anchor     uint64
	After      int
}

func (s *ClientState) commandOutputPath() string {
	directory := stringValue(s.Snapshot["state_dir"])
	session := s.Session()
	if directory == "" || strings.ContainsRune(directory, '\x00') || !validSessionID(session) {
		return ""
	}
	return filepath.Join(directory, "sessions", session, "command-output.json")
}
func (s *ClientState) commandPage() *SavedPage {
	if page := s.viewPage(); page != nil {
		return &SavedPage{Session: page.Session, Index: page.Index}
	}
	if !s.Busy && s.pager().Index != nil {
		return &SavedPage{Session: copyStringPointer(s.pager().Session), Index: int(*s.pager().Index)}
	}
	return nil
}
func (s *ClientState) LoadCommandOutput() {
	s.CommandOutput = nil
	path := s.commandOutputPath()
	if path == "" {
		return
	}
	bytes, ok, e := ReadPrivateBytes(path, MaxCommandOutputBytes)
	if e != nil || !ok {
		return
	}
	var root map[string]jsontext.Value
	if json.Unmarshal(bytes, &root) != nil || root["blocks"].Kind() != '[' {
		return
	}
	var rawBlocks []map[string]jsontext.Value
	if json.Unmarshal(root["blocks"], &rawBlocks) != nil {
		return
	}
	if len(rawBlocks) > MaxCommandOutputBlocks {
		return
	}
	var saved []SavedCommandBlock
	for _, raw := range rawBlocks {
		if raw["text"].Kind() != '"' {
			return
		}
		block := SavedCommandBlock{Text: BoundedText(stringValue(raw["text"]), MaxCommandOutputText)}
		if raw["command"].Kind() == '"' {
			command := stringValue(raw["command"])
			block.Command = &command
		}
		block.Page = decodeSavedPage(raw["page"])
		block.Submission = snapshotUint(raw["submission"])
		block.Anchor = snapshotUint(raw["anchor"])
		if after := optionalPageUint(raw["after"]); after != nil {
			block.After = int(*after)
		}
		if block.Page == nil {
			block.Submission = s.Submissions
		}
		saved = append(saved, block)
	}
	s.CommandOutput = saved
}
func decodeSavedPage(raw jsontext.Value) *SavedPage {
	if raw.Kind() != '[' {
		return nil
	}
	parts := jsonArray(raw)
	if len(parts) != 2 || parts[1].Kind() != '0' {
		return nil
	}
	var index uint64
	if json.Unmarshal(parts[1], &index) != nil {
		return nil
	}
	page := &SavedPage{Index: int(index)}
	if parts[0].Kind() == '"' {
		session := stringValue(parts[0])
		page.Session = &session
	} else if parts[0].Kind() != 'n' {
		return nil
	}
	return page
}
func encodeSavedPage(page *SavedPage) any {
	if page == nil {
		return nil
	}
	if page.Session == nil {
		return []any{nil, page.Index}
	}
	return []any{*page.Session, page.Index}
}
func (s *ClientState) saveCommandOutput() {
	if len(s.CommandOutput) > MaxCommandOutputBlocks {
		s.CommandOutput = s.CommandOutput[len(s.CommandOutput)-MaxCommandOutputBlocks:]
	}
	path := s.commandOutputPath()
	if path == "" {
		return
	}
	encode := func() ([]byte, bool) {
		raw := make([]any, 0, len(s.CommandOutput))
		for _, block := range s.CommandOutput {
			entry := map[string]any{
				"text":       block.Text,
				"page":       encodeSavedPage(block.Page),
				"submission": block.Submission,
				"anchor":     block.Anchor,
				"after":      block.After,
			}
			if block.Command != nil {
				entry["command"] = *block.Command
			}
			raw = append(raw, entry)
		}
		bytes, e := json.Marshal(map[string]any{"blocks": raw})
		if e != nil {
			return nil, false
		}
		return bytes, true
	}
	for {
		bytes, ok := encode()
		if !ok {
			return
		}
		if len(bytes) <= MaxCommandOutputBytes {
			if e := WritePrivateAtomic(path, bytes); e != nil {
				s.Note("Could not save command output: "+e.Error(), time.Now())
			}
			return
		}
		if len(s.CommandOutput) == 0 {
			return
		}
		s.CommandOutput = s.CommandOutput[1:]
	}
}
func (s *ClientState) RecordCommandOutput(text string) {
	blocks := s.sectionBlocks()
	anchor := uint64(0)
	if len(blocks) > 0 {
		anchor = blocks[len(blocks)-1].Content
	}
	var command *string
	if s.CommandSource != "" {
		normalized := BoundedText(strings.Join(strings.Fields(s.CommandSource), " "), MaxCommandOutputCommand)
		command = &normalized
	}
	s.CommandOutput = append(s.CommandOutput, SavedCommandBlock{
		Text:       BoundedText(text, MaxCommandOutputText),
		Command:    command,
		Page:       s.commandPage(),
		Submission: s.Submissions,
		Anchor:     anchor,
		After:      len(blocks),
	})
	s.saveCommandOutput()
}
func (s *ClientState) AdvanceLiveCommands() {
	for i := range s.CommandOutput {
		block := &s.CommandOutput[i]
		if block.Page == nil && block.Submission == s.Submissions {
			block.Submission = saturatingAdd(s.Submissions, 1)
		}
	}
}
func (s *ClientState) AttachLiveCommands() {
	p := s.pager()
	if !p.FollowLatest || !p.AtLastPage() || p.Index == nil {
		return
	}
	page := &SavedPage{Session: copyStringPointer(p.Session), Index: int(*p.Index)}
	changed := false
	for i := range s.CommandOutput {
		block := &s.CommandOutput[i]
		if block.Page == nil && block.Submission == s.Submissions {
			block.Page = &SavedPage{Session: copyStringPointer(page.Session), Index: page.Index}
			changed = true
		}
	}
	if changed {
		s.saveCommandOutput()
	}
}
func (s *ClientState) viewCommands() []SavedCommandBlock {
	page := s.commandPage()
	var result []SavedCommandBlock
	for _, block := range s.CommandOutput {
		if block.Page != nil {
			if page != nil && block.Page.Index == page.Index && sameOptionalString(block.Page.Session, page.Session) {
				result = append(result, block)
			}
		} else if !s.pageSelected() && block.Submission == s.Submissions {
			result = append(result, block)
		}
	}
	return result
}
func (s *ClientState) InsertCommandBlocks(blocks *[]Block, seen map[string]int) {
	floor := 0
	for _, saved := range s.viewCommands() {
		text := saved.Text
		if saved.Command != nil {
			text = "$ " + *saved.Command + "\n" + saved.Text
		}
		section := Section{Kind: KindCommand, Text: text}
		at := saved.After
		for i := len(*blocks) - 1; i >= 0; i-- {
			if (*blocks)[i].Content == saved.Anchor {
				at = i + 1
				break
			}
		}
		at = max(min(at, len(*blocks)), floor)
		block := Block{Content: ContentHash(section), Section: section, ID: UniqueID(Fingerprint(section), seen)}
		*blocks = append(*blocks, Block{})
		copy((*blocks)[at+1:], (*blocks)[at:])
		(*blocks)[at] = block
		floor = at + 1
	}
}
