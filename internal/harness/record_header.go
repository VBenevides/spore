package harness

import (
	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/agent"
)

// recordHeader holds only the fields needed to classify a journal entry.
// It never owns a second decoded record or retains an index of raw payloads.
type recordHeader struct{ kind, role string }

// readRecordHeader validates one complete object, including skipped payloads.
func readRecordHeader(record jsontext.Value) recordHeader {
	header := agent.ReadHeader(record)
	return recordHeader{header.Kind, header.Role}
}
