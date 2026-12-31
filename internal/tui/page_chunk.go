package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"slices"
	"unicode/utf8"
)

// Section's semantic kind is supplied by structured server data, never inferred
// from body text. Images are inert labels until a separate resolver admits them.
type Section struct {
	Kind   string   `json:"kind"`
	Text   string   `json:"text"`
	Images []string `json:"images,omitempty"`
}

func (s Section) Collapsible() bool {
	return s.Kind == "tool" || s.Kind == "error" || s.Kind == "skill" || s.Kind == "thinking"
}

// The server cuts a page at 24,000 characters and masks secrets afterwards. A
// marker is longer than the value that it replaces, up to six times for the
// shortest values.
const maxPageRunes = 6 * 24576

type PageChunk struct {
	Index, Offset               uint
	Text                        string
	Sections                    []Section
	PromptID, Total, NextOffset *uint64
	Favorite, Detached          bool
	Archived                    *bool
}

func optionalPageUint(raw jsontext.Value) *uint64 {
	var n uint64
	if raw.Kind() != '0' || json.Unmarshal(raw, &n) != nil {
		return nil
	}
	return &n
}
func optionalPageBool(raw jsontext.Value) *bool {
	var b bool
	if raw.Kind() != 't' && raw.Kind() != 'f' || json.Unmarshal(raw, &b) != nil {
		return nil
	}
	return &b
}

// DecodePageChunk validates before exposing a page to the reader. Its caller
// must retain the session identity of the request: the response body alone must
// never redirect a main-session page read into a detached session.
func DecodePageChunk(raw jsontext.Value) (PageChunk, error) {
	var page PageChunk
	object := jsonObject(raw)
	index := optionalPageUint(object["index"])
	if index == nil || uint64(uint(*index)) != *index {
		return page, errors.New("invalid page index")
	}
	if object["text"].Kind() != '"' {
		return page, errors.New("invalid page content")
	}
	text := stringValue(object["text"])
	if utf8.RuneCountInString(text) > maxPageRunes {
		return page, errors.New("invalid page content")
	}
	offset := optionalPageUint(object["offset"])
	if offset == nil || uint64(uint(*offset)) != *offset {
		return page, errors.New("invalid page offset")
	}
	var sections []Section
	if blocks := object["blocks"]; blocks != nil && blocks.Kind() != 'n' {
		if blocks.Kind() != '[' {
			return page, errors.New("invalid page sections")
		}
		values := jsonArray(blocks)
		if len(values) > 128 {
			return page, errors.New("oversized page sections")
		}
		for _, value := range values {
			fields := jsonObject(value)
			kind := stringValue(fields["kind"])
			if !slices.Contains([]string{"user", "assistant", "tool", "error", "skill", "thinking", "notice", "timer", "exec", "command", "job"}, kind) || fields["text"].Kind() != '"' {
				return page, errors.New("invalid page sections")
			}
			section := Section{Kind: kind, Text: stringValue(fields["text"])}
			if images := fields["images"]; images != nil {
				if images.Kind() != '[' || json.Unmarshal(images, &section.Images) != nil {
					return page, errors.New("invalid page sections")
				}
			}
			sections = append(sections, section)
		}
	}
	characters, imageBytes := 0, 0
	for _, section := range sections {
		characters += utf8.RuneCountInString(section.Text)
		if characters > maxPageRunes {
			return page, errors.New("oversized page sections")
		}
		if len(section.Images) > 4 {
			return page, errors.New("invalid page image attachment")
		}
		for _, label := range section.Images {
			if !safeSnapshotImage(label) {
				return page, errors.New("invalid page image attachment")
			}
			imageBytes += len(label)
			if imageBytes > 8192 {
				return page, errors.New("invalid page image attachment")
			}
		}
	}
	page = PageChunk{Index: uint(*index), Offset: uint(*offset), Text: text, Sections: sections, PromptID: optionalPageUint(object["prompt_id"]), Total: optionalPageUint(object["total"]), NextOffset: optionalPageUint(object["next_offset"]), Archived: optionalPageBool(object["archived"])}
	if favorite := optionalPageBool(object["favorite"]); favorite != nil {
		page.Favorite = *favorite
	}
	if detached := optionalPageBool(object["detached"]); detached != nil {
		page.Detached = *detached
	}
	return page, nil
}
