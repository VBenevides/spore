package harness

import "encoding/json/jsontext"

// usageValues reads one usage record. It is the shared accounting rule of the
// session summary, pages, and application snapshots.
func usageValues(record jsontext.Value) (uint64, uint64, uint64, uint64, bool) {
	if recordKind(record) != "usage" {
		return 0, 0, 0, 0, false
	}
	o, ok := parseObject(record)
	if !ok {
		return 0, 0, 0, 0, false
	}
	var input, output, read, write uint64
	if usage, ok := objectObject(o, "usage"); ok {
		input, _ = objectUint(usage, "input_tokens")
		output, _ = objectUint(usage, "output_tokens")
		read, _ = objectUint(usage, "cache_read_tokens")
		write, _ = objectUint(usage, "cache_write_tokens")
	}
	return input, output, read, write, true
}

// regularUsage reports conversation usage, not auxiliary requests.
func regularUsage(record jsontext.Value) bool {
	o, ok := parseObject(record)
	if !ok {
		return false
	}
	_, hasSource := o["source"]
	return !hasSource
}

func lastPromptTokens(records []jsontext.Value) (uint64, bool) {
	var tokens uint64
	found := false
	for _, record := range records {
		input, _, read, write, ok := usageValues(record)
		if !ok || !regularUsage(record) {
			continue
		}
		value := saturatingAdd(saturatingAdd(input, read), write)
		if value > 0 {
			tokens, found = value, true
		}
	}
	return tokens, found
}
