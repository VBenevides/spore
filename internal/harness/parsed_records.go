package harness

import (
	"encoding/json/jsontext"
	"math"
	"slices"
	"unsafe"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
)

// parsedRecords is one reading of a record list. It classifies each record once
// and decodes each stored message at most once, so that validation and history
// share the work. The records must not change while the value is in use.
type parsedRecords struct {
	records, metadata []jsontext.Value
	// ids index the few distinct headers, which costs one byte for each record.
	ids     []uint8
	headers []recordHeader
	*decodeCache
}

// decodeCache keeps decoded messages, so that the readings of one resume
// decode each stored message once. It is not safe for concurrent use.
type decodeCache struct {
	// entries are keyed by the record bytes, which no one changes in place.
	entries map[recordBytes]*parsedEntry
	// originals are keyed by the record index of one journal.
	originals map[int]*parsedEntry
	held      int // bytes of the originals
	decodes   int
}

// originalsLimit bounds the archived messages that stay decoded. Their records
// are stubs, so a copy of each one would undo the memory that stubs save. A
// message beyond the limit is decoded again.
const originalsLimit = 4 << 20

type recordBytes struct {
	data *byte
	size int
}

// parsedEntry is what one record object holds.
type parsedEntry struct {
	present, stub bool
	message       models.Message
	err           error
}

func parseSessionRecords(records []jsontext.Value) *parsedRecords {
	return parseCached(records, nil)
}

// parseCached reads records with the decoded messages of cache, which can be nil.
func parseCached(records []jsontext.Value, cache *decodeCache) *parsedRecords {
	if cache == nil {
		cache = &decodeCache{}
	}
	p := &parsedRecords{records: records, metadata: make([]jsontext.Value, len(records)),
		ids: make([]uint8, len(records)), decodeCache: cache}
	known := map[recordHeader]uint8{}
	for index, record := range records {
		var header recordHeader
		p.metadata[index], header = classifyRecord(record)
		id, ok := known[header]
		if !ok {
			if len(p.headers) == unindexedHeader {
				p.ids[index] = unindexedHeader
				continue
			}
			id = uint8(len(p.headers))
			known[header], p.headers = id, append(p.headers, header)
		}
		p.ids[index] = id
	}
	return p
}

// unindexedHeader marks a record beyond the header table, which only a journal
// with unusual record types needs.
const unindexedHeader = math.MaxUint8

func (p *parsedRecords) header(index int) recordHeader {
	if id := p.ids[index]; id != unindexedHeader {
		return p.headers[id]
	}
	return readRecordHeader(p.records[index])
}

func (p *parsedRecords) kind(index int) string { return p.header(index).kind }

// Records without a message share these values.
var plainEntry, stubbedEntry = &parsedEntry{}, &parsedEntry{stub: true}

func (p *decodeCache) parse(record jsontext.Value) *parsedEntry {
	entry := parseEntry(record)
	if entry.present {
		p.decodes++
	}
	return entry
}

// parseEntry reads one record. It changes no shared state.
func parseEntry(record jsontext.Value) *parsedEntry {
	if record.Kind() != '{' {
		return plainEntry
	}
	header := agent.ReadHeader(record)
	// An empty header is an entry without these members or an invalid one.
	value := member(record, "message")
	if value == nil {
		if header.Stub {
			return stubbedEntry
		}
		return plainEntry
	}
	entry := &parsedEntry{present: true, stub: header.Stub}
	entry.message, entry.err = decodeModelMessage(value)
	return entry
}

// parallelRecords is the record count that repays a decode on all cores.
const parallelRecords = 64

// decodeAll decodes the messages that are not decoded yet, for a caller that
// reads every one of them.
func (p *parsedRecords) decodeAll() {
	var missing []int
	for index, record := range p.records {
		if p.entries[recordBytes{unsafe.SliceData(record), len(record)}] == nil {
			missing = append(missing, index)
		}
	}
	if len(missing) < parallelRecords {
		return
	}
	results := make([]*parsedEntry, len(missing))
	forEachIndex(len(missing), func(i int) { results[i] = parseEntry(p.records[missing[i]]) })
	if p.entries == nil {
		p.entries = make(map[recordBytes]*parsedEntry, len(missing))
	}
	for i, index := range missing {
		record := p.records[index]
		key := recordBytes{unsafe.SliceData(record), len(record)}
		if p.entries[key] == nil {
			p.entries[key] = results[i]
			if results[i].present {
				p.decodes++
			}
		}
	}
}

func (p *parsedRecords) entry(index int) *parsedEntry {
	record := p.records[index]
	key := recordBytes{unsafe.SliceData(record), len(record)}
	entry := p.entries[key]
	if entry == nil {
		entry = p.parse(record)
		if p.entries == nil {
			p.entries = map[recordBytes]*parsedEntry{}
		}
		p.entries[key] = entry
	}
	return entry
}

// keepOriginal stores the decoded message of the record at index, if the
// limit allows it.
func (p *decodeCache) keepOriginal(index int, entry *parsedEntry) {
	// The fixed part covers the entry itself.
	size := 256 + len(entry.message.Text) + len(entry.message.ProviderData)
	for _, image := range entry.message.Images {
		size += len(image.Data)
	}
	for _, call := range entry.message.ToolCalls {
		size += len(call.Arguments)
	}
	if p.originals[index] != nil || p.held+size > originalsLimit {
		return
	}
	if p.originals == nil {
		p.originals = map[int]*parsedEntry{}
	}
	p.held += size
	p.originals[index] = entry
}

// message returns a copy of the message that the record itself holds. present
// is false when the record holds none.
func (p *parsedRecords) message(index int) (message models.Message, present bool, err error) {
	entry := p.entry(index)
	if !entry.present || entry.err != nil {
		return models.Message{}, entry.present, entry.err
	}
	return copyParsedMessage(entry.message), true, nil
}

func (p *parsedRecords) isStub(index int) bool {
	return agent.IsArchived(p.records[index]) || p.entry(index).stub
}

// sessionMessage is ArchiveMessage with the shared decode.
func (p *parsedRecords) sessionMessage(index int) (models.Message, bool) {
	if !matchesKind(p.kind(index), "message", "tool_outcome") {
		return models.Message{}, false
	}
	// Archived records and stubs hold identities only.
	if record := p.records[index]; record.Kind() == '{' {
		if message, present, err := p.message(index); present {
			return message, err == nil
		}
	}
	return ArchiveMessage(p.records[index])
}

// original returns a copy of the message that the archive holds for a stub.
// missing is the error for an absent archive record.
func (p *parsedRecords) original(index int, archive *ArchiveReader, missing error) (models.Message, error) {
	entry := p.originals[index]
	if entry == nil {
		records, err := archive.Read(index, index+1)
		if err != nil {
			return models.Message{}, err
		}
		if len(records) == 0 {
			return models.Message{}, missing
		}
		entry = p.parse(records[0])
		p.keepOriginal(index, entry)
	}
	if !entry.present {
		return models.Message{}, errMissingMessage
	}
	if entry.err != nil {
		return models.Message{}, entry.err
	}
	return copyParsedMessage(entry.message), nil
}

// copyParsedMessage copies every mutable part. An empty list stays empty and an
// absent list stays absent.
func copyParsedMessage(message models.Message) models.Message {
	out := message
	out.ToolCalls = slices.Clone(message.ToolCalls)
	for i := range out.ToolCalls {
		out.ToolCalls[i].Arguments = slices.Clone(out.ToolCalls[i].Arguments)
	}
	out.Images = slices.Clone(message.Images)
	for i := range out.Images {
		if source := out.Images[i].Source; source != nil {
			value := *source
			out.Images[i].Source = &value
		}
	}
	if message.ToolCallID != nil {
		id := *message.ToolCallID
		out.ToolCallID = &id
	}
	out.ProviderData = slices.Clone(message.ProviderData)
	return out
}
