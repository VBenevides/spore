package harness

import (
	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/models"
)

type viewCache struct {
	// decoded is set from a resume until the first history page read.
	decoded *decodeCache
	view    *historyView
	images  imageCache
	pages   sessionPageMetadata
}

func (c *viewCache) history(records []jsontext.Value, archive *ArchiveReader, images, session string) ([]models.Message, error) {
	extended := false
	if c.view != nil {
		extended = c.view.extend(records)
	}
	if !extended {
		c.view = nil
		view, err := buildParsedView(parseCached(records, c.decoded), archive)
		if err != nil {
			return nil, err
		}
		c.view = view
	}
	view := c.view
	messages := make([]models.Message, len(view.messages))
	for i, message := range view.messages {
		messages[i] = cloneMessage(message)
	}
	if len(view.pending) > 0 {
		messages = closeInterruptedCalls(messages)
	}
	if c.images.parts == nil {
		c.images.parts = map[string]cachedImage{}
	}
	rehydrateImages(messages, images, session, &c.images)
	return messages, nil
}

type historyView struct {
	records  int
	messages []models.Message
	pending  map[string]bool
	prompts  map[uint64]bool
	timed    map[uint64]bool
}

func buildHistoryView(records []jsontext.Value, archive *ArchiveReader) (*historyView, error) {
	return buildParsedView(parseSessionRecords(records), archive)
}

func buildParsedView(parsed *parsedRecords, archive *ArchiveReader) (*historyView, error) {
	records, metadata := parsed.records, parsed.metadata
	parsed.decodeAll()
	messages, err := restoreWithMetadata(parsed, archive)
	if err != nil {
		return nil, err
	}
	prompts := map[uint64]bool{}
	timed := map[uint64]bool{}
	for index, record := range metadata {
		header := parsed.header(index)
		kind := header.kind
		if kind == "message" && header.role == "user" {
			prompts[uint64(index)+1] = true
		}
		if kind == "interaction_timing" {
			if id, ok := recordUint(record, "prompt_id"); ok {
				timed[id] = true
			}
		}
	}
	pending, err := pendingParsed(parsed)
	if err != nil {
		return nil, err
	}
	return &historyView{records: len(records), messages: messages, pending: pending, prompts: prompts, timed: timed}, nil
}

func (v *historyView) message(position int, kind string, record jsontext.Value) bool {
	o, ok := parseObject(record)
	if !ok {
		return false
	}
	messageValue, present := o["message"]
	if !present {
		return false
	}
	message, err := decodeModelMessage(messageValue)
	if err != nil {
		return false
	}
	if kind == "tool_outcome" {
		id, ok := objectString(o, "id")
		if !ok {
			return false
		}
		delete(v.pending, id)
	}
	if message.Role != "assistant" && len(message.ToolCalls) > 0 {
		return false
	}
	switch message.Role {
	case "user":
		v.prompts[uint64(position)+1] = true
	case "assistant":
		for _, call := range message.ToolCalls {
			if len(v.prompts) == 0 || v.pending[call.ID] {
				return false
			}
			v.pending[call.ID] = true
		}
	}
	if message.ToolCallID != nil {
		delete(v.pending, *message.ToolCallID)
	}
	v.messages = append(v.messages, message)
	return true
}

func (v *historyView) timing(record jsontext.Value) bool {
	o, ok := parseObject(record)
	if !ok {
		return false
	}
	typeName, ok := objectString(o, "type")
	if !ok || typeName != "interaction_timing" {
		return false
	}
	promptID, ok := objectUint(o, "prompt_id")
	if !ok {
		return false
	}
	_, elapsedOK := objectUint(o, "elapsed_ms")
	if !elapsedOK {
		return false
	}
	status, ok := objectString(o, "status")
	if !ok {
		return false
	}
	// Deny unknown members.
	for key := range o {
		if key != "type" && key != "prompt_id" && key != "elapsed_ms" && key != "status" {
			return false
		}
	}
	if status != "completed" && status != "failed" && status != "cancelled" {
		return false
	}
	if !v.prompts[promptID] || v.timed[promptID] {
		return false
	}
	v.timed[promptID] = true
	return true
}

func (v *historyView) extend(records []jsontext.Value) bool {
	if len(records) < v.records {
		return false
	}
	for offset, record := range records[v.records:] {
		position := v.records + offset
		if recordIsStub(record) {
			return false
		}
		kind := recordKind(record)
		switch kind {
		case "usage", "empty_reply", "provider_failure", "pi_session":
		case "tool_intent":
			id, ok := recordString(record, "id")
			if !ok {
				return false
			}
			v.pending[id] = true
		case "message", "tool_outcome":
			if !v.message(position, kind, record) {
				return false
			}
		case "interaction_timing":
			if !v.timing(record) {
				return false
			}
		default:
			return false
		}
	}
	v.records = len(records)
	return true
}
