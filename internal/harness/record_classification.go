package harness

import "encoding/json/jsontext"

// These private values contain classification fields only. They are never
// persisted, returned to callers, or used to decode model message contents.
var messageClassifications = map[recordHeader]jsontext.Value{
	{"message", "user"}:      jsontext.Value(`{"type":"message","message":{"role":"user"}}`),
	{"message", "assistant"}: jsontext.Value(`{"type":"message","message":{"role":"assistant"}}`),
	{"message", "tool"}:      jsontext.Value(`{"type":"message","message":{"role":"tool"}}`),
	{"message", "system"}:    jsontext.Value(`{"type":"message","message":{"role":"system"}}`),
	{"tool_outcome", "tool"}: jsontext.Value(`{"type":"tool_outcome","message":{"role":"tool"}}`),
}

// classificationRecords validates each header once for a bulk read. Validators
// that inspect only message type/role share the small classification value.
// Control records and unusual headers retain their original input.
// Rebuilding at the read boundary also handles mutable Records API callers
// without a global cache or a second retained copy of journal payloads.
func classificationRecords(records []jsontext.Value) []jsontext.Value {
	metadata := make([]jsontext.Value, len(records))
	for index, record := range records {
		metadata[index], _ = classifyRecord(record)
	}
	return metadata
}

// classifyRecord returns the value that validators read and the header of one record.
func classifyRecord(record jsontext.Value) (jsontext.Value, recordHeader) {
	header := readRecordHeader(record)
	if classified, ok := messageClassifications[header]; ok {
		return classified, header
	}
	return record, header
}
