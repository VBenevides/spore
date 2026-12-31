package harness

import "encoding/json/jsontext"

type sessionSummary struct {
	usage   [4]uint64
	context *contextSize
}

type contextSize struct {
	tokens    uint64
	estimated bool
}

func sessionSummaryFromRecords(records []jsontext.Value) sessionSummary {
	var summary sessionSummary
	for _, record := range records {
		summary.observe(record)
	}
	return summary
}

func (s *sessionSummary) observe(record jsontext.Value) {
	switch recordKind(record) {
	case "context_checkpoint_reset":
		s.context = nil
	case "context_checkpoint":
		if tokens, ok := recordUint(record, "context_tokens"); ok {
			s.context = &contextSize{tokens: tokens, estimated: true}
		} else {
			s.context = nil
		}
	case "pi_session":
		if tokens, ok := recordUint(record, "context_tokens"); ok {
			s.context = &contextSize{tokens: tokens, estimated: true}
		}
	default:
		input, output, read, write, ok := usageValues(record)
		if !ok || !regularUsage(record) {
			return
		}
		s.usage[0] = saturatingAdd(s.usage[0], input)
		s.usage[1] = saturatingAdd(s.usage[1], output)
		s.usage[2] = saturatingAdd(s.usage[2], read)
		s.usage[3] = saturatingAdd(s.usage[3], write)
		tokens := saturatingAdd(saturatingAdd(input, read), write)
		if tokens > 0 {
			s.context = &contextSize{tokens: tokens}
		}
	}
}

func (s *sessionSummary) usageTotals() (uint64, uint64, uint64, uint64) {
	return s.usage[0], s.usage[1], s.usage[2], s.usage[3]
}

func (s *sessionSummary) lastContextSize() (tokens uint64, estimated, known bool) {
	if s.context == nil {
		return 0, false, false
	}
	return s.context.tokens, s.context.estimated, true
}
