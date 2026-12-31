package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"unicode"
	"unicode/utf8"
)

func stringValue(raw jsontext.Value) string {
	var s string
	if raw.Kind() == '"' {
		_ = json.Unmarshal(raw, &s)
	}
	return s
}
func jsonObject(raw jsontext.Value) map[string]jsontext.Value {
	var object map[string]jsontext.Value
	_ = json.Unmarshal(raw, &object)
	return object
}
func jsonArray(raw jsontext.Value) []jsontext.Value {
	var values []jsontext.Value
	_ = json.Unmarshal(raw, &values)
	return values
}
func safeSnapshotImage(image string) bool {
	if image == "" || len(image) > 1024 || strings.HasPrefix(image, "/") {
		return false
	}
	for _, c := range image {
		if unicode.IsControl(c) {
			return false
		}
	}
	for _, part := range strings.Split(image, "/") {
		if part == ".." {
			return false
		}
	}
	return true
}

// SnapshotEntries decodes only the durable display fields. Image labels never
// trigger filesystem access. A renderer must separately resolve/authorize them.
func SnapshotEntries(snapshot jsontext.Value) []Entry {
	object := jsonObject(snapshot)
	var entries []Entry
	for _, raw := range jsonArray(object["messages"]) {
		message := jsonObject(raw)
		role := "message"
		if message["role"].Kind() == '"' {
			role = stringValue(message["role"])
		}
		if string(message["is_error"]) == "true" {
			role = "error"
		}
		text := stringValue(message["text"])
		var images []string
		for _, rawImage := range jsonArray(message["images"]) {
			image := stringValue(rawImage)
			if safeSnapshotImage(image) {
				images = append(images, image)
				if len(images) == 8 {
					break
				}
			}
		}
		if role != "user" {
			entries = append(entries, Entry{Role: role, Text: text, Images: images})
			continue
		}
		explicit := jsonArray(message["skills"])
		if len(explicit) > 0 {
			for _, rawSkill := range explicit {
				skill := jsonObject(rawSkill)
				if skill["name"].Kind() == '"' && skill["text"].Kind() == '"' {
					entries = append(entries, Entry{Role: "skill", Text: stringValue(skill["name"]) + "\n" + stringValue(skill["text"])})
				}
			}
		} else {
			var skills []Entry
			skills, text = skillEnvelopes(text)
			entries = append(entries, skills...)
		}
		if text != "" {
			entries = append(entries, Entry{Role: "user", Text: text, Images: images})
		}
	}
	return entries
}
func validSkillName(name string) bool {
	if name == "" || len(name) > 64 {
		return false
	}
	for _, c := range name {
		if (c < 'a' || c > 'z') && (c < 'A' || c > 'Z') && (c < '0' || c > '9') && c != '_' && c != '-' {
			return false
		}
	}
	return true
}
func skillEnvelopes(text string) ([]Entry, string) {
	lines := strings.Split(strings.TrimSuffix(text, "\n"), "\n")
	if text == "" {
		lines = nil
	}
	for i := range lines {
		lines[i] = strings.TrimSuffix(lines[i], "\r")
	}
	var skills []Entry
	var remainder []string
	for i := 0; i < len(lines); i++ {
		line := lines[i]
		trimmed := strings.TrimSpace(line)
		name := ""
		if start := strings.Index(trimmed, `name="`); start >= 0 {
			rest := trimmed[start+6:]
			if end := strings.IndexByte(rest, '"'); end >= 0 {
				name = rest[:end]
				for _, pair := range [][2]string{{"&quot;", "\""}, {"&lt;", "<"}, {"&gt;", ">"}, {"&amp;", "&"}, {"&#39;", "'"}} {
					name = strings.ReplaceAll(name, pair[0], pair[1])
				}
			}
		}
		if strings.HasPrefix(trimmed, "<skill ") && validSkillName(name) {
			start := i + 1
			i = start
			for i < len(lines) && strings.TrimSpace(lines[i]) != "</skill>" {
				i++
			}
			body := strings.Trim(strings.Join(lines[start:i], "\n"), "\n")
			if i < len(lines) && utf8.RuneCountInString(body) <= 16000 {
				skills = append(skills, Entry{Role: "skill", Text: name + "\n" + body})
				continue
			}
			remainder = append(remainder, line)
			remainder = append(remainder, lines[start:i]...)
			break
		}
		remainder = append(remainder, line)
	}
	return skills, strings.TrimSpace(strings.Join(remainder, "\n"))
}
