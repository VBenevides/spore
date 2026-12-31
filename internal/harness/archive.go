package harness

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	StubKey            = "archived_stub"
	minJournalBytes    = 1024 * 1024
	archivePlaceholder = "[archived]"
)

type archiveKind int

const (
	archiveCheckpoint archiveKind = iota
	archiveProjection
)

type archivePlan struct {
	boundary         int
	kind             archiveKind
	latestProjection *int
}

func (p archivePlan) isCheckpoint() bool { return p.kind == archiveCheckpoint }

// containsAt searches for a needle whose byte at anchor is rare in JSON.
// A search from a quote stops at almost every member.
func containsAt(haystack, needle []byte, anchor int) bool {
	for from := anchor; from < len(haystack); from++ {
		found := bytes.IndexByte(haystack[from:], needle[anchor])
		if found < 0 {
			return false
		}
		from += found
		if bytes.HasPrefix(haystack[from-anchor:], needle) {
			return true
		}
	}
	return false
}

// scanPlan finds the archive boundary. It parses only lines that can select one.
var (
	checkpointType = []byte(`"type":"context_checkpoint`)
	projectionType = []byte(`"type":"pi_session"`)
)

func scanPlan(read *bufio.Reader) (archivePlan, bool) {
	var latestCheckpoint *struct{ position, boundary int }
	var latestProjection *int
	position := 0
	for {
		line, err := read.ReadBytes('\n')
		if len(line) == 0 || line[len(line)-1] != '\n' {
			break
		}
		_ = err
		checkpointLine := containsAt(line, checkpointType, bytes.IndexByte(checkpointType, 'k'))
		projectionLine := containsAt(line, projectionType, bytes.IndexByte(projectionType, '_'))
		if !checkpointLine && !projectionLine {
			position++
			continue
		}
		record, ok := parseObject(line[:len(line)-1])
		if !ok {
			return archivePlan{}, false
		}
		entryValue, present := record["entry"]
		if !present {
			return archivePlan{}, false
		}
		entry, ok := parseObject(entryValue)
		if !ok {
			return archivePlan{}, false
		}
		kind, _ := objectString(entry, "type")
		switch kind {
		case "context_checkpoint_reset":
			latestCheckpoint = nil
		case "context_checkpoint":
			active, ok := objectUint(entry, "active_from")
			if !ok || active == 0 {
				return archivePlan{}, false
			}
			boundary := int(active - 1)
			if boundary > 0 {
				latestCheckpoint = &struct{ position, boundary int }{position, boundary}
			}
		case "pi_session":
			if position > 0 {
				p := position
				latestProjection = &p
			}
		}
		position++
	}
	var boundary int
	var kinds archiveKind
	switch {
	case latestCheckpoint != nil && latestProjection != nil && *latestProjection >= latestCheckpoint.position:
		boundary, kinds = *latestProjection, archiveProjection
	case latestCheckpoint != nil:
		boundary, kinds = latestCheckpoint.boundary, archiveCheckpoint
	case latestProjection != nil:
		boundary, kinds = *latestProjection, archiveProjection
	default:
		return archivePlan{}, false
	}
	if boundary <= 0 {
		return archivePlan{}, false
	}
	return archivePlan{boundary: boundary, kind: kinds, latestProjection: latestProjection}, true
}

func isToolOutcomeLine(line []byte) bool {
	return bytes.Contains(line, []byte(`"type":"tool_outcome"`))
}
func isProjectionLine(line []byte) bool { return bytes.Contains(line, []byte(`"type":"pi_session"`)) }

func smallFields(entry object, keys ...string) object {
	kept := object{}
	for _, key := range keys {
		if value, ok := entry[key]; ok {
			kept[key] = cloneValue(value)
		}
	}
	return kept
}

func cloneValue(value jsontext.Value) jsontext.Value {
	if value == nil {
		return nil
	}
	return append(jsontext.Value(nil), value...)
}

func projectionCompact(entry jsontext.Value) (jsontext.Value, bool) {
	o, ok := parseObject(entry)
	if !ok || recordKind(entry) != "pi_session" {
		return nil, false
	}
	stubbed := false
	if marker, present := o[StubKey]; present {
		if b, ok := valueBool(marker); ok && b {
			stubbed = true
		}
	}
	data, dataOK := objectObject(o, "data")
	entriesPresent := false
	if dataOK {
		if entries, ok := data["entries"]; ok && entries.Kind() == '[' {
			entriesPresent = true
		}
	}
	if !stubbed && !entriesPresent {
		return nil, false
	}
	kept := smallFields(o, "type", "identity", "context_tokens")
	if dataOK {
		if header, present := data["header"]; present && header.Kind() != 'n' {
			kept["data"] = mustJSON(map[string]any{"header": header})
		}
	}
	return mustJSON(kept), true
}

func stubEntry(entry jsontext.Value) jsontext.Value {
	kind := recordKind(entry)
	o, ok := parseObject(entry)
	if !ok {
		return entry
	}
	switch kind {
	case "message", "tool_outcome":
		return packedMessage(entry, o)
	case "reasoning":
		kept := smallFields(o, "type")
		kept[StubKey] = jsontext.Value("true")
		return mustJSON(kept)
	case "context_checkpoint":
		kept := object{}
		for key, value := range o {
			kept[key] = cloneValue(value)
		}
		kept["summary"] = mustJSON(archivePlaceholder)
		return mustJSON(kept)
	case "pi_session":
		kept := smallFields(o, "type", "identity", "context_tokens")
		if data, ok := objectObject(o, "data"); ok {
			if header, present := data["header"]; present && header.Kind() != 'n' {
				kept["data"] = mustJSON(map[string]any{"header": header})
			}
		}
		kept[StubKey] = jsontext.Value("true")
		return mustJSON(kept)
	}
	return entry
}

func packedMessage(original jsontext.Value, o object) jsontext.Value {
	if kind, _ := objectString(o, "type"); kind == "tool_outcome" {
		if id, present := o["id"]; !present || id.Kind() != '"' {
			return original
		}
	}
	message, ok := objectObject(o, "message")
	if !ok {
		return original
	}
	roleName, ok := objectString(message, "role")
	if !ok {
		return original
	}
	role, known := map[string]int{"user": 0, "assistant": 1, "tool": 2, "system": 3}[roleName]
	if !known {
		return original
	}
	kind, _ := objectString(o, "type")
	toolOutcome := 0
	if kind == "tool_outcome" {
		toolOutcome = 1
	}
	fields := []jsontext.Value{
		jsontext.Value(fmt.Sprintf("%d", agent.ArchivedTag)),
		jsontext.Value(fmt.Sprintf("%d", toolOutcome)),
		jsontext.Value(fmt.Sprintf("%d", role)),
	}
	callID, hasCallID := message["tool_call_id"]
	callIDIsString := hasCallID && callID.Kind() == '"'
	var calls []jsontext.Value
	hasCalls := false
	if value, present := message["tool_calls"]; present {
		if items, ok := parseArray(value); ok && len(items) > 0 {
			calls, hasCalls = items, true
		}
	}
	if callIDIsString || hasCalls {
		if hasCallID {
			fields = append(fields, cloneValue(callID))
		} else {
			fields = append(fields, jsonNull())
		}
	}
	if hasCalls {
		ids := []jsontext.Value{}
		for _, call := range calls {
			callObj, ok := parseObject(call)
			if !ok {
				continue
			}
			if id, ok := objectString(callObj, "id"); ok {
				ids = append(ids, mustJSON(id))
			}
		}
		fields = append(fields, mustJSON(ids))
	}
	messageCallID, messageHasCallID := message["tool_call_id"]
	if kind == "tool_outcome" && (!messageHasCallID || string(o["id"]) != string(messageCallID)) {
		for len(fields) < 5 {
			fields = append(fields, jsonNull())
		}
		if id, present := o["id"]; present {
			fields = append(fields, cloneValue(id))
		} else {
			fields = append(fields, jsonNull())
		}
	}
	return mustJSON(fields)
}

// ArchiveMessage reads the role and call identities of a message record.
func ArchiveMessage(record jsontext.Value) (models.Message, bool) {
	if !matchesKind(recordKind(record), "message", "tool_outcome") {
		return models.Message{}, false
	}
	fields := archivedFieldsValue(record)
	var o object
	if fields == nil {
		parsed, ok := parseObject(record)
		if !ok {
			return models.Message{}, false
		}
		o = parsed
		if message, present := o["message"]; present {
			decoded, err := decodeModelMessage(message)
			if err != nil {
				return models.Message{}, false
			}
			return decoded, true
		}
		if !recordIsStub(record) {
			return models.Message{}, false
		}
	}
	var callsValue jsontext.Value
	if fields != nil {
		if len(fields) > 4 {
			callsValue = fields[4]
		}
	} else {
		callsValue = o["calls"]
	}
	message := models.Message{Role: recordRole(record), ToolCalls: []models.ToolCall{}}
	if items, ok := parseArray(callsValue); ok {
		for _, item := range items {
			if id, ok := valueString(item); ok {
				message.ToolCalls = append(message.ToolCalls, models.ToolCall{ID: id, Arguments: jsonNull()})
			}
		}
	}
	var callValue jsontext.Value
	if fields != nil {
		if len(fields) > 3 {
			callValue = fields[3]
		}
	} else {
		callValue = o["call"]
	}
	if id, ok := valueString(callValue); ok {
		message.ToolCallID = &id
	}
	message.ProviderData = jsonNull()
	return message, true
}

type archiveLite struct {
	records  []jsontext.Value
	offsets  []uint64
	durable  uint64
	complete bool
}

type projectionMessage struct {
	source  *int
	message models.Message
}

type projectionHistory struct {
	header   *jsontext.Value
	messages []projectionMessage
}

func projectionInvalid() error { return errors.New("invalid slim projection boundary") }

func sameSourceValue(expected, actual jsontext.Value) bool {
	es, eok := valueString(expected)
	as, aok := valueString(actual)
	if eok && aok {
		e, eerr := agent.ParseSource(es)
		a, aerr := agent.ParseSource(as)
		if eerr == nil && aerr == nil {
			return e == a
		}
		return es == as
	}
	return string(expected) == string(actual)
}

func validProjectionIdentity(identity jsontext.Value, header jsontext.Value) bool {
	object, ok := parseObject(identity)
	if !ok || len(object) == 0 {
		return false
	}
	if value, present := object["implementation"]; present {
		if s, ok := valueString(value); !ok || s != "rust-pi-v1" {
			return false
		}
	}
	if value, present := object["composition"]; present {
		if comp, ok := parseObject(value); !ok || len(comp) == 0 {
			return false
		}
	}
	if header == nil {
		return true
	}
	headerObject, ok := parseObject(header)
	if !ok {
		return true
	}
	backendValue, present := headerObject["agent_backend"]
	if !present || backendValue.Kind() != '{' {
		return true
	}
	backend, ok := parseObject(backendValue)
	if !ok {
		return true
	}
	if expected, present := backend["implementation"]; present {
		actual, has := object["implementation"]
		if !has || string(actual) != string(expected) {
			return false
		}
	}
	composition, _ := objectObject(object, "composition")
	return sameComposition(backend, composition)
}

func sameComposition(backend, composition object) bool {
	actual := func(key string) (jsontext.Value, bool) {
		if composition == nil {
			return nil, false
		}
		value, present := composition[key]
		return value, present
	}
	keys := append([]string{"preset"}, agent.Parts...)
	for _, key := range keys {
		expected, present := backend[key]
		if !present {
			continue
		}
		value, has := actual(key)
		if !has || !sameSourceValue(expected, value) {
			return false
		}
	}
	for _, key := range []string{"spore_version", "pi_version"} {
		expected, present := backend[key]
		if !present {
			continue
		}
		value, has := actual(key)
		if has && string(value) == string(expected) {
			continue
		}
		if expected.Kind() == 'n' && !has {
			continue
		}
		return false
	}
	return true
}

func rehydrateImages(messages []models.Message, images, session string, cache *imageCache) {
	for i := range messages {
		kept := messages[i].Images[:0]
		for _, image := range messages[i].Images {
			if image.Data != "" {
				kept = append(kept, image)
				continue
			}
			if image.Source == nil || !strings.HasPrefix(*image.Source, SessionImagePrefix) {
				kept = append(kept, image)
				continue
			}
			part, ok := loadSessionPart(images, session, *image.Source, cache)
			if !ok {
				continue
			}
			kept = append(kept, part)
		}
		messages[i].Images = kept
	}
}

type imageCache struct {
	parts map[string]cachedImage
	bytes int
}

type cachedImage struct {
	stamp imageStamp
	part  models.ImagePart
}

func (c *imageCache) evict(source string) {
	if c == nil {
		return
	}
	if old, ok := c.parts[source]; ok {
		c.bytes -= len(old.part.Data)
		delete(c.parts, source)
	}
}

func cloneImagePart(part models.ImagePart) models.ImagePart {
	if part.Source != nil {
		source := *part.Source
		part.Source = &source
	}
	return part
}

func loadSessionPart(images, session, source string, cache *imageCache) (models.ImagePart, bool) {
	stamp, err := sessionImageStamp(images, session, source)
	if err != nil {
		cache.evict(source)
		return models.ImagePart{}, false
	}
	if cache != nil {
		if known, ok := cache.parts[source]; ok && known.stamp == stamp {
			return cloneImagePart(known.part), true
		}
	}
	cache.evict(source)
	mediaType, data, err := sessionImageBytes(images, session, source)
	if err != nil {
		return models.ImagePart{}, false
	}
	part, err := models.NewImagePart(mediaType, data, &source)
	if err != nil {
		return models.ImagePart{}, false
	}
	if cache != nil {
		if cache.bytes+len(part.Data) > models.MaxTotalImageBytes {
			cache.parts = map[string]cachedImage{}
			cache.bytes = 0
		}
		if len(part.Data) <= models.MaxTotalImageBytes {
			cache.bytes += len(part.Data)
			cache.parts[source] = cachedImage{stamp, cloneImagePart(part)}
		}
	}
	return part, true
}

func (p *projectionHistory) observe(index int, entry jsontext.Value) error {
	if index == 0 && p.header == nil {
		value := cloneValue(entry)
		p.header = &value
	}
	kind := recordKind(entry)
	if kind == "context_checkpoint" || kind == "context_checkpoint_reset" {
		return projectionInvalid()
	}
	if kind == "prompt_withdrawn" {
		id, ok := recordUint(entry, "prompt_id")
		if !ok || id == 0 {
			return projectionInvalid()
		}
		position := -1
		for i := len(p.messages) - 1; i >= 0; i-- {
			if p.messages[i].source != nil && uint64(*p.messages[i].source) == id-1 {
				position = i
				break
			}
		}
		if position < 0 {
			return projectionInvalid()
		}
		p.messages = append(p.messages[:position], p.messages[position+1:]...)
		return nil
	}
	if kind == "tool_reconciliation" {
		message, err := recoveryMessage(entry)
		if err != nil {
			return err
		}
		p.messages = append(p.messages, projectionMessage{message: message})
		return nil
	}
	if kind == "steering" {
		text, ok := recordString(entry, "text")
		if !ok {
			return projectionInvalid()
		}
		index := -1
		for i := len(p.messages) - 1; i >= 0; i-- {
			if p.messages[i].message.Role == "user" {
				index = i
				break
			}
		}
		if index < 0 {
			return projectionInvalid()
		}
		appendSteeringText(&p.messages[index].message, text)
		return nil
	}
	if agent.IsContinuation(entry) {
		message, err := agent.ContinuationMessage(entry)
		if err != nil {
			return err
		}
		p.messages = append(p.messages, projectionMessage{message: message})
		return nil
	}
	if matchesKind(kind, "message", "tool_outcome") {
		o, ok := parseObject(entry)
		if !ok {
			return errors.New("missing field `message`")
		}
		value, present := o["message"]
		if !present {
			return errors.New("missing field `message`")
		}
		message, err := decodeModelMessage(value)
		if err != nil {
			return err
		}
		source := index
		p.messages = append(p.messages, projectionMessage{source: &source, message: message})
	}
	return nil
}

func marshalHistoryMessages(messages []models.Message) ([]byte, error) {
	copies := make([]models.Message, len(messages))
	for i, message := range messages {
		copies[i] = cloneMessage(message)
		if copies[i].ToolCalls == nil {
			copies[i].ToolCalls = []models.ToolCall{}
		}
		for j := range copies[i].ToolCalls {
			if len(copies[i].ToolCalls[j].Arguments) == 0 {
				copies[i].ToolCalls[j].Arguments = jsonNull()
			} else {
				copies[i].ToolCalls[j].Arguments = mustEncodeRaw(copies[i].ToolCalls[j].Arguments)
			}
		}
		if len(copies[i].ProviderData) == 0 || copies[i].ProviderData.Kind() == 'n' {
			copies[i].ProviderData = nil
		} else {
			copies[i].ProviderData = mustEncodeRaw(copies[i].ProviderData)
		}
	}
	return json.Marshal(copies, jsontext.AllowInvalidUTF8(true), json.Deterministic(true))
}

// mustEncodeRaw normalizes a raw value with its sorted-member form, matching
// serde_json Value inside a struct.
func mustEncodeRaw(value jsontext.Value) jsontext.Value {
	data, err := protocol.Canonical([]byte(value))
	if err != nil {
		return value
	}
	return data
}

func (p *projectionHistory) historyDigest(images, session string, cache *imageCache) (uint64, string, error) {
	messages := make([]models.Message, len(p.messages))
	for i, item := range p.messages {
		messages[i] = cloneMessage(item.message)
	}
	if images != "" {
		rehydrateImages(messages, images, session, cache)
	}
	data, err := marshalHistoryMessages(messages)
	if err != nil {
		return 0, "", err
	}
	sum := sha256.Sum256(data)
	return uint64(len(messages)), hex.EncodeToString(sum[:]), nil
}

func (p *projectionHistory) validate(candidate jsontext.Value, images, session string, cache *imageCache) error {
	o, ok := parseObject(candidate)
	if !ok || recordKind(candidate) != "pi_session" {
		return projectionInvalid()
	}
	data, ok := objectObject(o, "data")
	if !ok {
		return projectionInvalid()
	}
	if entries, present := data["entries"]; !present || entries.Kind() != '[' {
		return projectionInvalid()
	}
	if header, present := data["header"]; present {
		headerObj, ok := parseObject(header)
		if !ok {
			return projectionInvalid()
		}
		kind, _ := objectString(headerObj, "type")
		if kind != "session" {
			return projectionInvalid()
		}
	}
	var header jsontext.Value
	if p.header != nil {
		header = *p.header
	}
	identity, _ := o["identity"]
	if !validProjectionIdentity(identity, header) {
		return projectionInvalid()
	}
	count, ok := objectUint(o, "history_count")
	if !ok {
		return projectionInvalid()
	}
	hash, ok := objectString(o, "history_sha256")
	if !ok || len(hash) != 64 {
		return projectionInvalid()
	}
	for _, b := range []byte(hash) {
		if (b < '0' || b > '9') && (b < 'a' || b > 'f') && (b < 'A' || b > 'F') {
			return projectionInvalid()
		}
	}
	actualCount, digest, err := p.historyDigest(images, session, cache)
	if err != nil {
		return err
	}
	if actualCount != count || digest != hash {
		return projectionInvalid()
	}
	return nil
}

func checkProjection(projection **projectionHistory, position int, entry jsontext.Value, plan archivePlan, images, session string, cache *imageCache) error {
	if *projection == nil {
		return nil
	}
	if position < plan.boundary {
		return (*projection).observe(position, entry)
	}
	if position == plan.boundary {
		history := *projection
		*projection = nil
		return history.validate(entry, images, session, cache)
	}
	return nil
}

// checkedStub also keeps the decoded user messages, which validation reads again.
func checkedStub(entry jsontext.Value, index int, cache *decodeCache) (jsontext.Value, error) {
	kind := recordKind(entry)
	if kind == "message" || kind == "tool_outcome" {
		o, ok := parseObject(entry)
		if !ok {
			return nil, errors.New("missing field `message`")
		}
		mv, present := o["message"]
		if !present {
			return nil, errors.New("missing field `message`")
		}
		message, err := decodeModelMessage(mv)
		if err != nil {
			return nil, err
		}
		if cache != nil {
			cache.decodes++
			if message.Role == "user" {
				cache.keepOriginal(index, &parsedEntry{present: true, message: message})
			}
		}
	}
	return stubEntry(entry), nil
}

func parseArchive(read *bufio.Reader, plan archivePlan, images, session string, decoded *decodeCache) (archiveLite, error) {
	var records []jsontext.Value
	var offsets []uint64
	var durable uint64
	var projection *projectionHistory
	cache := &imageCache{parts: map[string]cachedImage{}}
	if plan.kind == archiveProjection {
		projection = &projectionHistory{}
	}
	for {
		line, err := read.ReadBytes('\n')
		if len(line) == 0 && err == io.EOF {
			return archiveLite{records: records, offsets: offsets, durable: durable, complete: true}, nil
		}
		if len(line) == 0 || line[len(line)-1] != '\n' {
			if err != nil && err != io.EOF {
				return archiveLite{}, err
			}
			return archiveLite{records: records, offsets: offsets, durable: durable, complete: false}, nil
		}
		if err != nil && err != io.EOF {
			return archiveLite{}, err
		}
		version, id, parent, entry, decodeErr := decodeJournalLine(line[:len(line)-1])
		if decodeErr != nil {
			return archiveLite{}, decodeErr
		}
		position := len(records)
		if version != 1 || id != uint64(position)+1 || !parentMatches(parent, position) {
			return archiveLite{}, errors.New("unsupported version or corrupt session chain")
		}
		if recordIsStub(entry) {
			return archiveLite{}, errors.New("archived metadata is not a durable journal entry")
		}
		if err := checkProjection(&projection, position, entry, plan, images, session, cache); err != nil {
			return archiveLite{}, err
		}
		offsets = append(offsets, durable)
		if position < plan.boundary {
			stubbed, err := checkedStub(entry, position, decoded)
			if err != nil {
				return archiveLite{}, err
			}
			records = append(records, stubbed)
		} else {
			records = append(records, entry)
		}
		durable += uint64(len(line))
	}
}

// ArchiveReader reads original archived records back from disk by offset.
type ArchiveReader struct {
	file    *os.File
	offsets []uint64
}

func newArchiveReader(file *os.File, offsets []uint64) *ArchiveReader {
	return &ArchiveReader{file: file, offsets: append([]uint64(nil), offsets...)}
}

// Archived is the number of archived records.
func (a *ArchiveReader) Archived() int { return max(0, len(a.offsets)-1) }

// Read returns original records start..end within the archive.
func (a *ArchiveReader) Read(start, end int) ([]jsontext.Value, error) {
	if start < 0 || start > end || end > a.Archived() {
		return nil, errors.New("archived range is out of bounds")
	}
	from := a.offsets[start]
	length := a.offsets[end] - from
	section := io.NewSectionReader(a.file, int64(from), int64(length))
	reader := bufio.NewReaderSize(section, 64*1024)
	var records []jsontext.Value
	for index := start; index < end; index++ {
		line, err := reader.ReadBytes('\n')
		if len(line) == 0 || line[len(line)-1] != '\n' {
			return nil, errors.New("archived record is incomplete")
		}
		if err != nil && err != io.EOF {
			return nil, err
		}
		version, id, _, entry, decodeErr := decodeJournalLine(line[:len(line)-1])
		if decodeErr != nil {
			return nil, decodeErr
		}
		if version != 1 || id != uint64(index)+1 {
			return nil, errors.New("archived record does not match its place")
		}
		if recordIsStub(entry) {
			return nil, errors.New("archived metadata is not a durable journal entry")
		}
		records = append(records, entry)
	}
	return records, nil
}
