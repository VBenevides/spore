// Shared model-facing core arguments. Native operations keep their own strict
// validation and receipt checks; aliases must never overwrite one another.
package tools

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
)

const (
	readLineCap  = 2_000
	maxReadFiles = 16
)

func readProperties(m jmap) error {
	for _, key := range mapKeysSorted(m) {
		if key != "path" && key != "offset" && key != "limit" {
			return denied("unknown read field; read accepts path, offset, and limit, or a files[] array")
		}
	}
	if value, ok := m["path"]; !ok {
		return denied("read requires a string path in each entry")
	} else if _, ok := jsonAsString(value); !ok {
		return denied("read requires a string path in each entry")
	}
	for _, field := range []string{"offset", "limit"} {
		if value, ok := m[field]; ok {
			number, valid := jsonAsUint(value)
			if !valid || number == 0 {
				return denied(field + " must be a positive whole number")
			}
			if field == "limit" {
				m[field] = jsonNumberValue(min(number, readLineCap))
			}
		}
	}
	return nil
}

func prepareArguments(name string, arguments jsontext.Value) (m jmap, err error) {
	defer func() {
		if err != nil {
			err = coreArgumentError(name, err)
		}
	}()
	m, ok := jsonParseObject(arguments)
	if !ok {
		if arguments.Kind() == '{' {
			return nil, denied("invalid JSON object; remove duplicate keys")
		}
		return nil, denied("tool arguments must be an object")
	}
	if err := normalizeCoreAliases(name, m); err != nil {
		return nil, err
	}
	switch name {
	case "read":
		if err := prepareRead(m); err != nil {
			return nil, err
		}
	case "bash":
		if err := prepareBash(m); err != nil {
			return nil, err
		}
	case "edit":
		if err := prepareEdits(m); err != nil {
			return nil, err
		}
	case "search":
		if err := prepareSearch(m); err != nil {
			return nil, err
		}
	}
	if err := validateCoreArguments(name, m); err != nil {
		return nil, err
	}
	return m, nil
}

func prepareRead(m jmap) error {
	if _, ok := m["files"]; ok {
		return prepareReadFiles(m)
	}
	for _, field := range []string{"offset", "limit"} {
		value, ok := m[field]
		if !ok {
			continue
		}
		number, valid := jsonAsUint(value)
		if !valid || number == 0 {
			return denied(field + " must be a positive whole number")
		}
		if field == "limit" {
			m[field] = jsonNumberValue(min(number, readLineCap))
		}
	}
	return nil
}

func prepareReadFiles(m jmap) error {
	if len(m) != 1 {
		return denied("read accepts either path or files[], not both")
	}
	if _, ok := m["path"]; ok {
		return denied("read accepts either path or files[], not both")
	}
	value, ok := m["files"]
	if !ok {
		return denied("files must be an array of read entries")
	}
	files, ok := jsonParseArray(value)
	if !ok {
		return denied("files must be an array of read entries")
	}
	if len(files) == 0 || len(files) > maxReadFiles {
		return denied("files must contain between 1 and 16 entries")
	}
	for i, file := range files {
		entry, ok := jsonParseObject(file)
		if !ok {
			return denied(fmt.Sprintf("files[%d] must be an object", i))
		}
		if err := readProperties(entry); err != nil {
			return denied(fmt.Sprintf("files[%d]: %s", i, err))
		}
		encoded, _ := json.Marshal(entry, json.Deterministic(true))
		files[i] = encoded
	}
	encoded, _ := json.Marshal(files, json.Deterministic(true))
	m["files"] = encoded
	return nil
}

func prepareBash(m jmap) error {
	_, hasTimeout := m["timeout"]
	_, hasTimeoutMS := m["timeout_ms"]
	if hasTimeout && hasTimeoutMS {
		return denied("use timeout (seconds) or timeout_ms, not both")
	}
	if value, ok := m["timeout"]; ok {
		delete(m, "timeout")
		seconds, valid := jsonAsUint(value)
		if !valid || seconds == 0 || seconds > ^uint64(0)/1000 {
			return denied("timeout must be positive whole seconds within the supported range")
		}
		m["timeout_ms"] = jsonNumberValue(seconds * 1000)
	}
	return nil
}

// prepareEdits normalizes the top-level edit and each files[] entry.
func prepareEdits(m jmap) error {
	if err := prepareEdit(m); err != nil {
		return err
	}
	if value, ok := m["files"]; ok {
		if files, ok := jsonParseArray(value); ok {
			for i, file := range files {
				if entry, ok := jsonParseObject(file); ok {
					if err := prepareEdit(entry); err != nil {
						return err
					}
					encoded, _ := json.Marshal(entry, json.Deterministic(true))
					files[i] = encoded
				}
			}
			encoded, _ := json.Marshal(files, json.Deterministic(true))
			m["files"] = encoded
		}
	}
	return nil
}

func prepareEdit(m jmap) error {
	_, hasSingleOld := m["old_text"]
	_, hasSingleNew := m["new_text"]
	hasSingle := hasSingleOld || hasSingleNew
	value, ok := m["edits"]
	if !ok {
		return nil
	}
	edits, ok := jsonParseArray(value)
	if !ok {
		return nil
	}
	camelCase := false
	for i, raw := range edits {
		edit, ok := jsonParseObject(raw)
		if !ok {
			continue
		}
		for _, pair := range [][2]string{{"oldText", "old_text"}, {"newText", "new_text"}} {
			from, to := pair[0], pair[1]
			_, hasFrom := edit[from]
			_, hasTo := edit[to]
			if hasFrom && hasTo {
				return denied("edit contains both " + from + " and " + to + "; use one spelling")
			}
			if hasFrom {
				camelCase = true
				edit[to] = edit[from]
				delete(edit, from)
			}
		}
		encoded, _ := json.Marshal(edit, json.Deterministic(true))
		edits[i] = encoded
	}
	encodedEdits, _ := json.Marshal(edits, json.Deterministic(true))
	m["edits"] = encodedEdits
	if len(edits) == 1 && camelCase && !hasSingle {
		if edit, ok := jsonParseObject(edits[0]); ok && len(edit) == 2 {
			if oldText, ok := edit["old_text"]; ok && string(oldText) == `""` {
				if newText, ok := edit["new_text"]; ok {
					if _, ok := jsonAsString(newText); ok {
						delete(m, "edits")
						m["old_text"] = oldText
						m["new_text"] = newText
					}
				}
			}
		}
	}
	return nil
}

var searchFields = []string{
	"path", "query", "queries", "kind", "limit", "include", "exclude",
	"regex", "case_insensitive", "context", "files_only",
}

func prepareSearch(m jmap) error {
	for _, key := range mapKeysSorted(m) {
		found := false
		for _, field := range searchFields {
			if key == field {
				found = true
				break
			}
		}
		if !found {
			return denied("unexpected search field " + rustQuote(key))
		}
	}
	_, hasQuery := m["query"]
	_, hasQueries := m["queries"]
	if hasQuery && hasQueries {
		return denied("search accepts query or queries[], not both")
	}
	kind := "text"
	if value, ok := m["kind"]; ok {
		if text, ok := jsonAsString(value); ok {
			kind = text
		}
	}
	if value, ok := m["query"]; ok {
		query, ok := jsonAsString(value)
		if !ok {
			return denied("search query must be a string")
		}
		if err := searchQuery(query, kind == "files"); err != nil {
			return err
		}
	}
	if value, ok := m["queries"]; ok {
		if err := searchQueries(value); err != nil {
			return err
		}
	}
	if kind != "files" && kind != "text" && kind != "declarations" {
		return denied("search kind must be files, text, or declarations")
	}
	if !hasQuery && !hasQueries && kind != "files" {
		return denied("search requires query or queries[]")
	}
	return searchBounds(m)
}

func searchQuery(query string, mayBeEmpty bool) error {
	if len(query) > 1024 || containsAny(query, "\n\r\x00") {
		return denied("search query must be at most 1024 bytes without control characters")
	}
	if query == "" && !mayBeEmpty {
		return denied("search query must not be empty")
	}
	return nil
}

func containsAny(text, chars string) bool {
	for _, r := range text {
		for _, c := range chars {
			if r == c {
				return true
			}
		}
	}
	return false
}

func searchQueries(value jsontext.Value) error {
	queries, ok := jsonParseArray(value)
	if !ok {
		return denied("search queries must be an array of strings")
	}
	if len(queries) == 0 || len(queries) > 16 {
		return denied("search queries must contain between 1 and 16 patterns")
	}
	for _, raw := range queries {
		query, ok := jsonAsString(raw)
		if !ok {
			return denied("search queries must be strings")
		}
		if err := searchQuery(query, false); err != nil {
			return err
		}
	}
	return nil
}

func searchBounds(m jmap) error {
	if value, ok := m["limit"]; ok {
		number, valid := jsonAsUint(value)
		if !valid || number == 0 {
			return denied("search limit must be a positive whole number")
		}
	}
	if value, ok := m["context"]; ok {
		number, valid := jsonAsUint(value)
		if !valid || number > 20 {
			return denied("search context must be between 0 and 20")
		}
	}
	return nil
}
