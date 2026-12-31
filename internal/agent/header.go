package agent

import (
	"bytes"
	"encoding/json/jsontext"
	"hash/maphash"
	"io"
	"strings"
	"sync"
)

// Header holds the fields that classify a journal entry.
type Header struct {
	Kind, Role string
	// Stub marks a shortened copy of an archived entry.
	Stub bool
}

// A turn reads the header of every record many times. Each distinct record is
// validated once. The cache keys a record by a hash of its content, so a changed
// record is a new key and the cache keeps no record alive.

// headerEntries bounds the cache. A journal holds few distinct headers, so an
// entry is a hash and a one-byte index into them.
const headerEntries = 1 << 18

const headerKinds = 1 << 8

var headerSeed = maphash.MakeSeed()

var headers = struct {
	sync.RWMutex
	ids      map[uint64]uint8
	known    map[Header]uint8
	distinct []Header
}{ids: map[uint64]uint8{}, known: map[Header]uint8{}}

func cachedHeader(sum uint64) (Header, bool) {
	headers.RLock()
	defer headers.RUnlock()
	id, ok := headers.ids[sum]
	if !ok {
		return Header{}, false
	}
	return headers.distinct[id], true
}

func keepHeader(sum uint64, header Header) {
	headers.Lock()
	defer headers.Unlock()
	id, ok := headers.known[header]
	if !ok {
		// Unusual record types stay uncached.
		if len(headers.distinct) == headerKinds {
			return
		}
		id = uint8(len(headers.distinct))
		// The strings of a header can share the memory of a decoder.
		header.Kind, header.Role = strings.Clone(header.Kind), strings.Clone(header.Role)
		headers.known[header], headers.distinct = id, append(headers.distinct, header)
	}
	if len(headers.ids) >= headerEntries {
		clear(headers.ids)
	}
	headers.ids[sum] = id
}

type headerDecoder struct {
	buffer  bytes.Buffer
	decoder *jsontext.Decoder
}

var headerDecoders = sync.Pool{New: func() any {
	reader := new(headerDecoder)
	reader.decoder = jsontext.NewDecoder(&reader.buffer)
	return reader
}}

// ReadHeader validates one complete entry, including the skipped payloads, and
// returns its header. It is empty for invalid JSON, duplicate names, or
// trailing data.
func ReadHeader(record jsontext.Value) Header {
	if fields := archivedFields(record); fields != nil {
		return Header{Kind: archivedName(fields, 1, "message", "tool_outcome"),
			Role: archivedName(fields, 2, "user", "assistant", "tool", "system")}
	}
	sum := maphash.Bytes(headerSeed, record)
	if header, ok := cachedHeader(sum); ok {
		return header
	}
	header := scanHeader(record)
	keepHeader(sum, header)
	return header
}

func scanHeader(record jsontext.Value) Header {
	reader := headerDecoders.Get().(*headerDecoder)
	reader.buffer = *bytes.NewBuffer(record)
	reader.decoder.Reset(&reader.buffer)
	defer func() {
		// Drop the borrowed bytes before returning the decoder to the pool.
		reader.buffer = bytes.Buffer{}
		reader.decoder.Reset(&reader.buffer)
		headerDecoders.Put(reader)
	}()
	decoder := reader.decoder
	token, err := decoder.ReadToken()
	if err != nil || token.Kind() != '{' {
		return Header{}
	}
	var header Header
	var fallback string
	var nested bool
	for decoder.PeekKind() != '}' {
		token, err = decoder.ReadToken()
		if err != nil {
			return Header{}
		}
		switch token.String() {
		case "type":
			header.Kind, err = headerString(decoder)
		case "role":
			fallback, err = headerString(decoder)
		case "message":
			header.Role, nested, err = headerRole(decoder)
		case "archived_stub":
			header.Stub = decoder.PeekKind() == 't'
			err = decoder.SkipValue()
		default:
			err = decoder.SkipValue()
		}
		if err != nil {
			return Header{}
		}
	}
	if _, err = decoder.ReadToken(); err != nil {
		return Header{}
	}
	if _, err = decoder.ReadToken(); err != io.EOF {
		return Header{}
	}
	if !nested {
		header.Role = fallback
	}
	return header
}

func headerString(decoder *jsontext.Decoder) (string, error) {
	if decoder.PeekKind() != '"' {
		return "", decoder.SkipValue()
	}
	token, err := decoder.ReadToken()
	if err != nil {
		return "", err
	}
	return token.String(), nil
}

// headerRole returns message.role and whether it is a string.
func headerRole(decoder *jsontext.Decoder) (string, bool, error) {
	if decoder.PeekKind() != '{' {
		return "", false, decoder.SkipValue()
	}
	if _, err := decoder.ReadToken(); err != nil {
		return "", false, err
	}
	var role string
	var found bool
	for decoder.PeekKind() != '}' {
		token, err := decoder.ReadToken()
		if err != nil {
			return "", false, err
		}
		if token.String() == "role" {
			found = decoder.PeekKind() == '"'
			role, err = headerString(decoder)
		} else {
			err = decoder.SkipValue()
		}
		if err != nil {
			return "", false, err
		}
	}
	_, err := decoder.ReadToken()
	return role, found, err
}
