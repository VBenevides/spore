package tools

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
)

func renameAliases(m jmap, canonical string, aliases ...string) error {
	found := ""
	for _, field := range append([]string{canonical}, aliases...) {
		if _, ok := m[field]; !ok {
			continue
		}
		if found != "" {
			return denied("conflicting spellings for " + canonical + "; provide exactly one field")
		}
		found = field
	}
	if found != "" && found != canonical {
		m[canonical] = m[found]
		delete(m, found)
	}
	return nil
}

func normalizeCoreAliases(name string, m jmap) error {
	if err := normalizeEntryAliases(name, m); err != nil {
		return err
	}
	if name != "read" && name != "edit" {
		return nil
	}
	if files, ok := jsonParseArray(m["files"]); ok {
		for i, raw := range files {
			entry, ok := jsonParseObject(raw)
			if !ok {
				continue
			}
			if err := normalizeEntryAliases(name, entry); err != nil {
				return denied(fmt.Sprintf("files[%d]: %s", i, err))
			}
			files[i], _ = json.Marshal(entry, json.Deterministic(true))
		}
		m["files"], _ = json.Marshal(files, json.Deterministic(true))
	}
	return nil
}

func normalizeEntryAliases(name string, m jmap) error {
	if name == "read" || name == "write" || name == "edit" {
		if err := renameAliases(m, "path", "file_path", "filePath", "filename", "file", "absolute_path"); err != nil {
			return err
		}
	}
	var groups [][]string
	switch name {
	case "read":
		groups = [][]string{{"offset", "start_line", "line"}, {"limit", "lines", "max_lines"}}
	case "write":
		groups = [][]string{{"content", "contents", "text", "data"}}
	case "bash":
		groups = [][]string{{"command", "cmd", "script"}, {"timeout", "timeout_seconds", "timeoutSeconds", "timeout_sec"}}
	case "edit":
		groups = [][]string{{"old_text", "oldText", "old_string", "old_str", "old"}, {"new_text", "newText", "new_string", "new_str", "new"}}
	}
	for _, group := range groups {
		if err := renameAliases(m, group[0], group[1:]...); err != nil {
			return err
		}
	}
	if name == "edit" {
		if edits, ok := jsonParseArray(m["edits"]); ok {
			for i, raw := range edits {
				entry, ok := jsonParseObject(raw)
				if !ok {
					continue
				}
				for _, group := range [][]string{{"oldText", "old_string", "old_str", "old"}, {"newText", "new_string", "new_str", "new"}} {
					if err := renameAliases(entry, group[0], group[1:]...); err != nil {
						return denied(fmt.Sprintf("edits[%d]: %s", i, err))
					}
				}
				edits[i], _ = json.Marshal(entry, json.Deterministic(true))
			}
			m["edits"], _ = json.Marshal(edits, json.Deterministic(true))
		}
	}
	return nil
}

// NormalizeArguments runs before agent admission and is also used by direct
// execution. It never grants permission or changes the advertised schema.
func (b *Builtin) NormalizeArguments(raw jsontext.Value) (jsontext.Value, error) {
	m, err := prepareArguments(b.name, raw)
	if err != nil {
		return nil, err
	}
	return json.Marshal(m, json.Deterministic(true))
}

func (c *ComposedTool) NormalizeArguments(raw jsontext.Value) (jsontext.Value, error) {
	return c.native.NormalizeArguments(raw)
}
