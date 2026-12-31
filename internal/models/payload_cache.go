package models

// A conversation sends its whole history with each request. The encoded form of
// each message is kept, so that a request encodes mostly what is new.

import (
	"encoding/json/jsontext"
	"maps"
	"slices"
	"strconv"
	"strings"
	"sync"
)

const (
	// payloadCacheLimit bounds the text and the encoded bytes that are kept.
	payloadCacheLimit = 8 << 20
	// payloadCacheAge is the number of requests that an unused entry survives,
	// so that a side request does not push out the history of a turn.
	payloadCacheAge = 8
)

// itemForm holds the route settings that change the form of a message.
type itemForm struct {
	builder          uint8
	kind             Kind
	model            string
	noReplay, replay bool
}

const (
	chatItems uint8 = iota
	piItems
	anthropicItems
	responsesItems
	generateItems
)

// itemKey is everything that the encoded form of a message depends on. Equal
// keys give equal bytes, so a changed message never finds an older form.
type itemKey struct {
	form             itemForm
	role, text, rest string
}

type cachedItem struct {
	data []byte
	used uint64
}

type payloadCache struct {
	mu             sync.Mutex
	entries        map[itemKey]*cachedItem
	size           int
	request, swept uint64
	misses         int
}

var payloadItems = &payloadCache{}

// keyRest joins the other parts of a message, each with its length.
func keyRest(m Message, extra string) string {
	if m.ToolCallID == nil && len(m.ToolCalls) == 0 && len(m.ProviderData) == 0 && !m.IsError && extra == "" {
		return ""
	}
	var out strings.Builder
	part := func(text string) {
		out.WriteString(strconv.Itoa(len(text)))
		out.WriteByte(':')
		out.WriteString(text)
	}
	out.WriteString(strconv.FormatBool(m.IsError))
	if m.ToolCallID != nil {
		out.WriteByte('i')
		part(*m.ToolCallID)
	}
	for _, call := range m.ToolCalls {
		out.WriteByte('c')
		part(call.ID)
		part(call.Name)
		if call.Arguments != nil {
			part(string(call.Arguments))
		}
	}
	out.WriteByte('p')
	part(string(m.ProviderData))
	part(extra)
	return out.String()
}

// appendItems adds the encoding of each item to a comma-separated list.
func appendItems(list []byte, items ...any) []byte {
	for _, item := range items {
		if len(list) > 0 {
			list = append(list, ',')
		}
		list = append(list, mustEncode(item)...)
	}
	return list
}

// encodedList is the JSON text of an array.
type encodedList []byte

// messageList builds the array of one request.
type messageList struct {
	cache   *payloadCache
	form    itemForm
	request uint64
	parts   [][]byte
}

func (p *HTTPProvider) messageList(builder uint8) *messageList {
	c := payloadItems
	c.mu.Lock()
	defer c.mu.Unlock()
	c.request++
	form := itemForm{builder: builder, kind: p.kind, model: p.model.ID, noReplay: p.NoReasoningReplay}
	_, form.replay = p.replayedReasoning(Message{Role: "assistant", ProviderData: jsontext.Value(`{"` + SporeReasoningKey + `":""}`)})
	return &messageList{cache: c, form: form, request: c.request}
}

// add appends the items of one message that are not part of the history.
func (l *messageList) add(items ...any) {
	if part := appendItems(nil, items...); len(part) > 0 {
		l.parts = append(l.parts, part)
	}
}

// message appends the items of m. build gives them when no encoded form is
// kept. extra is anything else that build reads.
func (l *messageList) message(m Message, extra string, build func() ([]any, error)) error {
	// Image data is large, so a copy of it is not worth its memory.
	cached := len(m.Images) == 0
	var key itemKey
	if cached {
		key = itemKey{l.form, m.Role, m.Text, keyRest(m, extra)}
		if part, ok := l.cache.get(key, l.request); ok {
			if len(part) > 0 {
				l.parts = append(l.parts, part)
			}
			return nil
		}
	}
	items, err := build()
	if err != nil {
		return err
	}
	part := appendItems(nil, items...)
	if cached {
		l.cache.put(key, part, l.request)
	}
	if len(part) > 0 {
		l.parts = append(l.parts, part)
	}
	return nil
}

func (l *messageList) encoded() encodedList {
	size := 2 + len(l.parts)
	for _, part := range l.parts {
		size += len(part)
	}
	out := append(make([]byte, 0, size), '[')
	for i, part := range l.parts {
		if i > 0 {
			out = append(out, ',')
		}
		out = append(out, part...)
	}
	return append(out, ']')
}

func (c *payloadCache) get(key itemKey, request uint64) ([]byte, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	entry := c.entries[key]
	if entry == nil {
		c.misses++
		return nil, false
	}
	entry.used = request
	return entry.data, true
}

func entrySize(key itemKey, data []byte) int {
	return 128 + len(key.text) + len(key.rest) + len(data)
}

// put keeps data if the limit allows it. Entries of the latest requests stay,
// so a history above the limit keeps its first part.
func (c *payloadCache) put(key itemKey, data []byte, request uint64) {
	size := entrySize(key, data)
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.size+size > payloadCacheLimit && c.swept != request {
		c.swept = request
		maps.DeleteFunc(c.entries, func(key itemKey, entry *cachedItem) bool {
			if entry.used+payloadCacheAge >= request {
				return false
			}
			c.size -= entrySize(key, entry.data)
			return true
		})
	}
	if c.size+size > payloadCacheLimit || c.entries[key] != nil {
		return
	}
	if c.entries == nil {
		c.entries = map[itemKey]*cachedItem{}
	}
	c.entries[key] = &cachedItem{data, request}
	c.size += size
}

// encodeBody is mustEncode for a body that can hold encoded arrays.
func encodeBody(body object) jsontext.Value {
	size := 0
	var measure func(object)
	measure = func(o object) {
		for _, value := range o {
			switch value := value.(type) {
			case encodedList:
				size += len(value)
			case object:
				measure(value)
			}
		}
	}
	measure(body)
	if size == 0 {
		return mustEncode(body)
	}
	return appendObject(make([]byte, 0, size+size/8+4096), body)
}

// appendObject writes members in the order of the wire form.
func appendObject(out []byte, o object) []byte {
	out = append(out, '{')
	for i, name := range slices.Sorted(maps.Keys(o)) {
		if i > 0 {
			out = append(out, ',')
		}
		out, _ = jsontext.AppendQuote(out, name) // a fixed ASCII name
		out = append(out, ':')
		switch value := o[name].(type) {
		case encodedList:
			out = append(out, value...)
		case object:
			out = appendObject(out, value)
		default:
			out = append(out, mustEncode(value)...)
		}
	}
	return append(out, '}')
}
