package models

import (
	"encoding/binary"
	"hash/maphash"
	"sync"
	"unsafe"

	"github.com/VBenevides/spore/internal/protocol"
)

// A turn measures the whole history several times, but few messages are new.
// The cache keys a size by a hash of the full content, so a changed message is
// a new key and the cache keeps no message alive.

type measureKey struct {
	sum  uint64
	size int
}

// measure is the size of one message. contentBytes leaves out provider data.
// runes and encodedBytes include it and are -1 if it does not encode.
type measure struct {
	contentBytes, runes, encodedBytes int
}

// measureEntries bounds the cache.
const measureEntries = 1 << 16

var measureSeed = maphash.MakeSeed()

var measured = struct {
	sync.Mutex
	sizes map[measureKey]measure
}{sizes: map[measureKey]measure{}}

// unsafeString views bytes that are only read.
func unsafeString(data []byte) string { return unsafe.String(unsafe.SliceData(data), len(data)) }

// keyOf hashes every member of a message.
func keyOf(m Message) measureKey {
	var h maphash.Hash
	h.SetSeed(measureSeed)
	var word [8]byte
	number := func(value uint64) {
		binary.LittleEndian.PutUint64(word[:], value)
		h.Write(word[:])
	}
	size := 0
	// The length keeps the parts apart, and 0 marks an absent value.
	part := func(text string, present bool) {
		if !present {
			number(0)
			return
		}
		number(uint64(len(text)) + 1)
		number(maphash.String(measureSeed, text))
		size += len(text)
	}
	data := func(value []byte) { part(unsafeString(value), value != nil) }
	part(m.Role, true)
	part(m.Text, true)
	if m.IsError {
		number(1)
	} else {
		number(0)
	}
	if m.ToolCallID != nil {
		part(*m.ToolCallID, true)
	} else {
		part("", false)
	}
	number(uint64(len(m.ToolCalls)))
	for _, call := range m.ToolCalls {
		part(call.ID, true)
		part(call.Name, true)
		data(call.Arguments)
	}
	number(uint64(len(m.Images)))
	for _, image := range m.Images {
		part(image.MediaType, true)
		part(image.Data, true)
		if image.Source != nil {
			part(*image.Source, true)
		} else {
			part("", false)
		}
	}
	data(m.ProviderData)
	return measureKey{h.Sum64(), size}
}

func measureMessage(m Message) (measure, bool) {
	key := keyOf(m)
	measured.Lock()
	size, ok := measured.sizes[key]
	measured.Unlock()
	if ok {
		return size, true
	}
	if size, ok = measureNew(m); !ok {
		return size, false
	}
	measured.Lock()
	defer measured.Unlock()
	if len(measured.sizes) >= measureEntries {
		clear(measured.sizes)
	}
	measured.sizes[key] = size
	return size, true
}

// Measure keeps the size of m for a later estimate.
func (m Message) Measure() { measureMessage(m) }

// EncodedLen is the length of the encoded message with its provider data.
func (m Message) EncodedLen() (int, bool) {
	size, ok := measureMessage(m)
	return size.encodedBytes, ok && size.encodedBytes >= 0
}

func measureNew(m Message) (measure, bool) {
	content, chars, err := protocol.EncodedLen(m.content())
	if err != nil {
		return measure{}, false
	}
	size := measure{contentBytes: content, runes: chars, encodedBytes: content}
	if len(m.ProviderData) > 0 {
		data, chars, err := protocol.EncodedLen(m.ProviderData)
		if err != nil {
			size.runes, size.encodedBytes = -1, -1
			return size, true
		}
		// The data replaces the word "null".
		size.runes += chars - len("null")
		size.encodedBytes += data - len("null")
	}
	return size, true
}
