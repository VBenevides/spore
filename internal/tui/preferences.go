package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
)

// Read applies the interface entries of a settings reply. A missing or wrong
// value keeps the current choice. It reports the theme that the reply selects.
func (p *Preferences) Read(result jsontext.Value) (theme ThemeName, selected bool) {
	var snapshot struct {
		Entries []struct {
			Key   string         `json:"key"`
			Value jsontext.Value `json:"value"`
		} `json:"entries"`
	}
	if json.Unmarshal(result, &snapshot) != nil {
		return theme, false
	}
	boolean := func(raw jsontext.Value, target *bool) {
		if kind := raw.Kind(); kind == 't' || kind == 'f' {
			*target = kind == 't'
		}
	}
	for _, entry := range snapshot.Entries {
		text := stringValue(entry.Value)
		switch entry.Key {
		case "interface.composer_mode":
			if text == "default" || text == "vim" {
				p.Vim = text == "vim"
			}
		case "interface.composer_line_numbers":
			boolean(entry.Value, &p.ComposerLineNumbers)
		case "interface.colors":
			boolean(entry.Value, &p.Colors)
		case "interface.tool_details":
			boolean(entry.Value, &p.ToolDetails)
		case "interface.footer_details":
			boolean(entry.Value, &p.FooterDetails)
		case "interface.theme":
			if parsed, ok := ParseTheme(text); ok {
				p.Theme, theme, selected = parsed, parsed, true
			}
		case "interface.status_preset":
			if preset, ok := ParseStatusPreset(text); ok {
				p.StatusPreset = preset
			}
		case "interface.status_segments":
			var items []any
			if entry.Value.Kind() != '[' || json.Unmarshal(entry.Value, &items) != nil {
				continue
			}
			var names []string
			for _, item := range items {
				if name, ok := item.(string); ok {
					names = append(names, name)
				}
			}
			// Malformed entries keep the previous list. An empty list is valid.
			if segments := SanitizeSegmentNames(names); len(segments) > 0 || len(items) == 0 {
				p.StatusSegments = segments
			}
		}
	}
	return theme, selected
}
