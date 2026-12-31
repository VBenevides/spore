// Package agent runs the turns of a session.
package agent

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strconv"
)

// ArchivedTag marks an archived entry that is held in memory. It keeps
// identities, not message bodies. Journal writers reject it.
const ArchivedTag = -641_204

func archivedFields(record jsontext.Value) []jsontext.Value {
	if record.Kind() != '[' {
		return nil
	}
	var fields []jsontext.Value
	if json.Unmarshal(record, &fields) != nil || len(fields) == 0 || string(fields[0]) != strconv.Itoa(ArchivedTag) {
		return nil
	}
	return fields
}

// IsArchived reports an archived entry.
func IsArchived(record jsontext.Value) bool { return archivedFields(record) != nil }

func members(value jsontext.Value) map[string]jsontext.Value {
	var out map[string]jsontext.Value
	if value.Kind() != '{' || json.Unmarshal(value, &out) != nil {
		return nil
	}
	return out
}

func stringOf(value jsontext.Value) (string, bool) {
	var out string
	if value.Kind() != '"' || json.Unmarshal(value, &out) != nil {
		return "", false
	}
	return out, true
}

func archivedName(fields []jsontext.Value, index int, names ...string) string {
	if index < len(fields) {
		if n, err := strconv.ParseUint(string(fields[index]), 10, 64); err == nil && n < uint64(len(names)) {
			return names[n]
		}
	}
	return ""
}

// RecordKind is the entry type, or "".
func RecordKind(record jsontext.Value) string { return ReadHeader(record).Kind }

// RecordRole is the message role, or "".
func RecordRole(record jsontext.Value) string { return ReadHeader(record).Role }
