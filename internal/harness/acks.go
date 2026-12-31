// One-shot acknowledgements for inputs that must never act twice.
package harness

import (
	"encoding/json/jsontext"
	"fmt"

	"github.com/VBenevides/spore/internal/protocol"
)

// Acknowledgement record types.
const (
	AckJob      = "job_ack"
	AckQuestion = "question_ack"
)

// JobAckRecord builds the acknowledgement of one job completion.
func JobAckRecord(session, id, event string) jsontext.Value {
	return mustJSON(map[string]any{"type": AckJob, "session": session, "job": id, "event": event})
}

// QuestionAckRecord builds the acknowledgement of one answered question.
func QuestionAckRecord(session, questionID string) jsontext.Value {
	return mustJSON(map[string]any{"type": AckQuestion, "session": session, "question_id": questionID})
}

func acknowledged(records []jsontext.Value, kind, field string) map[string]struct{} {
	out := map[string]struct{}{}
	for _, record := range records {
		o, ok := parseObject(record)
		if !ok {
			continue
		}
		if value, _ := objectString(o, "type"); value != kind {
			continue
		}
		if id, ok := objectString(o, field); ok && id != "" {
			out[id] = struct{}{}
		}
	}
	return out
}

// JobEvents are completion events the session already consumed.
func JobEvents(records []jsontext.Value) map[string]struct{} {
	return acknowledged(records, AckJob, "event")
}

// ObservedJobEvents lists terminal job events that successful jobs outcomes
// showed to a model turn.
func ObservedJobEvents(records []jsontext.Value, session string) map[string]struct{} {
	calls := map[string]jsontext.Value{}
	events := map[string]struct{}{}
	for _, record := range records {
		o, ok := parseObject(record)
		if !ok {
			continue
		}
		kind, _ := objectString(o, "type")
		if kind == "message" {
			if message, ok := objectObject(o, "message"); ok {
				if role, _ := objectString(message, "role"); role == "assistant" {
					if toolCalls, ok := objectArray(message, "tool_calls"); ok {
						for _, call := range toolCalls {
							callObject, ok := parseObject(call)
							if !ok {
								continue
							}
							if id, ok := objectString(callObject, "id"); ok {
								calls[id] = call
							}
						}
					}
				}
			}
		}
		if kind != "tool_outcome" {
			continue
		}
		id, ok := objectString(o, "id")
		if !ok {
			continue
		}
		call, ok := calls[id]
		if !ok {
			continue
		}
		delete(calls, id)
		if event, ok := observedJobEvent(call, o, id, session); ok {
			events[event] = struct{}{}
		}
	}
	return events
}

func observedJobEvent(call jsontext.Value, record object, id, session string) (string, bool) {
	callObject, ok := parseObject(call)
	if !ok {
		return "", false
	}
	name, _ := objectString(callObject, "name")
	arguments, _ := objectObject(callObject, "arguments")
	action, _ := objectString(arguments, "action")
	if name != "jobs" || (action != "wait" && action != "output") {
		return "", false
	}
	message, ok := objectObject(record, "message")
	if !ok {
		return "", false
	}
	role, _ := objectString(message, "role")
	callID, _ := objectString(message, "tool_call_id")
	isError := true
	if raw, present := message["is_error"]; present {
		if parsed, ok := valueBool(raw); ok {
			isError = parsed
		}
	}
	if role != "tool" || callID != id || isError {
		return "", false
	}
	text, ok := objectString(message, "text")
	if !ok {
		return "", false
	}
	result, ok := parseTextObject(text)
	if !ok {
		return "", false
	}
	var summaryValue jsontext.Value
	if action == "output" {
		summaryValue = result["job"]
	} else {
		summaryValue = jsontext.Value(text)
	}
	if len(summaryValue) == 0 {
		return "", false
	}
	var summary protocol.JobSummary
	if protocol.Decode(summaryValue, &summary) != nil {
		return "", false
	}
	argID, _ := objectString(arguments, "id")
	if summary.SessionID != session || argID != summary.ID || summary.Status == protocol.JobRunning {
		return "", false
	}
	return fmt.Sprintf("%s:%s:%d", session, summary.ID, summary.Sequence), true
}

// AnsweredQuestions lists question identities the session answered.
func AnsweredQuestions(records []jsontext.Value) map[string]struct{} {
	return acknowledged(records, AckQuestion, "question_id")
}
