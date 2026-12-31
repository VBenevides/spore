package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"unicode"
	"unicode/utf8"
)

// SkillSpec is display metadata advertised by the harness snapshot. Paths and
// skill text never cross this boundary.
type SkillSpec struct {
	Name           string
	Description    string
	ModelInvocable bool
}

// ParseSkills reads bounded skill metadata from one raw snapshot.
func ParseSkills(snapshot map[string]jsontext.Value) []SkillSpec {
	raw := snapshot["skills"]
	if raw.Kind() != '[' {
		return nil
	}
	var items []jsontext.Value
	if json.Unmarshal(raw, &items) != nil {
		return nil
	}
	skills := make([]SkillSpec, 0)
	for _, item := range items {
		if len(skills) >= MaxSkills {
			break
		}
		object, ok := snapshotObject(item)
		if !ok {
			continue
		}
		rawName, ok := snapshotString(object["name"])
		if !ok || strings.ContainsFunc(rawName, unicode.IsControl) {
			continue
		}
		name := strings.TrimSpace(Sanitize(rawName))
		if name == "" || utf8.RuneCountInString(name) > MaxSkillName ||
			strings.ContainsFunc(name, func(character rune) bool {
				return unicode.IsControl(character) || unicode.IsSpace(character) || character == '/'
			}) {
			continue
		}
		rawDescription, _ := snapshotString(object["description"])
		description := strings.Map(func(character rune) rune {
			if unicode.IsControl(character) {
				return ' '
			}
			return character
		}, Sanitize(rawDescription))
		if utf8.RuneCountInString(description) > MaxSkillDescription {
			continue
		}
		invocable := object["model_invocable"] != nil && object["model_invocable"].Kind() == 't'
		skills = append(skills, SkillSpec{Name: name, Description: description, ModelInvocable: invocable})
	}
	return skills
}
