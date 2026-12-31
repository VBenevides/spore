package harness

import (
	"encoding/json/jsontext"
	"errors"
	"strings"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	maxBtwPrompt = 256 * 1024
	maxBtwReply  = 1024 * 1024
)

func pageKind(record jsontext.Value) string { return recordKind(record) }
func pageRole(record jsontext.Value) string { return recordRole(record) }

// IsPageStart reports whether a record starts a display page and whether it is
// a detached page.
func IsPageStart(record jsontext.Value) (detached bool, ok bool) {
	header := readRecordHeader(record)
	if header.kind == "message" && header.role == "user" {
		return false, true
	}
	switch header.kind {
	case "btw_message", "btw_pending":
		return true, true
	}
	return false, false
}

type pageSpan struct {
	start, end int
	detached   bool
}

func allPageBounds(records []jsontext.Value) []pageSpan {
	var bounds []pageSpan
	current := -1
	currentDetached := false
	for position, record := range records {
		detached, ok := IsPageStart(record)
		if !ok {
			continue
		}
		if current >= 0 && currentDetached && detached {
			continue
		}
		if current >= 0 {
			bounds = append(bounds, pageSpan{current, position, currentDetached})
		}
		current, currentDetached = position, detached
	}
	if current >= 0 {
		bounds = append(bounds, pageSpan{current, len(records), currentDetached})
	}
	return bounds
}

func withdrawnPrompts(records []jsontext.Value) map[uint64]bool {
	out := map[uint64]bool{}
	for _, record := range records {
		if recordKind(record) == "prompt_withdrawn" {
			if id, ok := recordUint(record, "prompt_id"); ok {
				out[id] = true
			}
		}
	}
	return out
}

// PageBounds returns page spans. A withdrawn prompt loses its page.
func PageBounds(records []jsontext.Value) []pageSpan {
	withdrawn := withdrawnPrompts(records)
	var out []pageSpan
	for _, span := range allPageBounds(records) {
		if !withdrawn[uint64(span.start)+1] {
			out = append(out, span)
		}
	}
	return out
}

func validateBtw(records []jsontext.Value) error {
	for _, record := range records {
		switch recordKind(record) {
		case "btw_pending":
			prompt, ok := recordString(record, "prompt")
			o, parsed := parseObject(record)
			if !parsed || !ok || len(o) != 2 || len(prompt) > maxBtwPrompt {
				return errors.New("invalid detached pending record")
			}
		case "btw_message":
			prompt, promptOK := recordString(record, "prompt")
			reply, replyOK := recordString(record, "reply")
			o, parsed := parseObject(record)
			if !parsed || !promptOK || !replyOK || len(o) != 3 ||
				len(prompt) > maxBtwPrompt || len(reply) > maxBtwReply {
				return errors.New("invalid detached message record")
			}
		}
	}
	return nil
}

func favorites(records []jsontext.Value) (map[uint64]bool, error) {
	prompts := map[uint64]bool{}
	for _, span := range allPageBounds(records) {
		prompts[uint64(span.start)+1] = true
	}
	favorites := map[uint64]bool{}
	for _, record := range records {
		if recordKind(record) != "page_favorite" {
			continue
		}
		var entry struct {
			protocol.Closed
			Type     string `json:"type"`
			PromptID uint64 `json:"prompt_id"`
			Favorite bool   `json:"favorite"`
		}
		if err := protocol.Decode(record, &entry); err != nil || entry.Type != "page_favorite" || !prompts[entry.PromptID] {
			return nil, errors.New("favorite refers to an unknown prompt")
		}
		favorites[entry.PromptID] = entry.Favorite
	}
	return favorites, nil
}

// PageStore is the journal interface that page mutations use.
type PageStore interface {
	Records() []jsontext.Value
	Append(record jsontext.Value) error
}

// SetFavorite stores a favorite marker and returns the page.
func SetFavorite(store PageStore, promptID uint64, favorite bool) (protocol.Page, error) {
	return SetFavoriteWithArchive(store, nil, promptID, favorite)
}

// SetFavoriteWithArchive validates archived users before storing a favorite.
func SetFavoriteWithArchive(store PageStore, archive *ArchiveReader, promptID uint64, favorite bool) (protocol.Page, error) {
	records := store.Records()
	if err := ValidateMetadataWithArchive(records, archive); err != nil {
		return protocol.Page{}, err
	}
	var page *protocol.Page
	for _, entry := range IndexPagesWithArchive(records, archive) {
		if entry.PromptID == promptID {
			copy := entry
			page = &copy
			break
		}
	}
	if page == nil {
		return protocol.Page{}, errors.New("prompt identity does not exist")
	}
	if page.Favorite != favorite {
		if err := store.Append(mustJSON(map[string]any{"type": "page_favorite", "prompt_id": promptID, "favorite": favorite})); err != nil {
			return protocol.Page{}, err
		}
		page.Favorite = favorite
	}
	return *page, nil
}

type timingRecord struct {
	protocol.Closed
	Type      string `json:"type"`
	PromptID  uint64 `json:"prompt_id"`
	ElapsedMS uint64 `json:"elapsed_ms"`
	Status    string `json:"status"`
}

func timings(records []jsontext.Value) (map[uint64]uint64, error) {
	started := map[uint64]bool{}
	out := map[uint64]uint64{}
	for index, record := range records {
		if pageKind(record) == "message" && pageRole(record) == "user" {
			started[uint64(index)+1] = true
		}
		if recordKind(record) != "interaction_timing" {
			continue
		}
		var entry timingRecord
		if err := protocol.Decode(record, &entry); err != nil {
			return nil, err
		}
		if entry.Type != "interaction_timing" || !started[entry.PromptID] ||
			(entry.Status != "completed" && entry.Status != "failed" && entry.Status != "cancelled") {
			return nil, errors.New("invalid or duplicate interaction timing")
		}
		if _, duplicate := out[entry.PromptID]; duplicate {
			return nil, errors.New("invalid or duplicate interaction timing")
		}
		out[entry.PromptID] = entry.ElapsedMS
	}
	return out, nil
}

// ElapsedMS returns the stored turn duration of one page.
func ElapsedMS(records []jsontext.Value, promptID uint64) (uint64, bool, error) {
	t, err := timings(records)
	if err != nil {
		return 0, false, err
	}
	value, ok := t[promptID]
	return value, ok, nil
}

// TurnTokens returns the token use of one page.
func TurnTokens(records []jsontext.Value, promptID uint64) (protocol.TimerTokens, error) {
	var span *pageSpan
	for _, candidate := range PageBounds(records) {
		if uint64(candidate.start)+1 == promptID {
			copy := candidate
			span = &copy
			break
		}
	}
	if span == nil {
		return protocol.TimerTokens{}, errors.New("prompt identity does not exist")
	}
	before, has := lastPromptTokens(records[:span.start])
	var beforePtr *uint64
	if has {
		beforePtr = &before
	}
	return spanTokens(beforePtr, records[span.start:span.end]), nil
}

func spanTokens(before *uint64, page []jsontext.Value) protocol.TimerTokens {
	var output uint64
	var after *uint64
	for _, record := range page {
		input, out, read, write, ok := usageValues(record)
		if !ok || !regularUsage(record) {
			continue
		}
		output = saturatingAdd(output, out)
		prompt := saturatingAdd(saturatingAdd(input, read), write)
		if prompt > 0 {
			prompt := prompt
			after = &prompt
		}
	}
	var delta int64
	if after != nil {
		if before == nil {
			delta = int64(*after)
		} else if *before != *after {
			delta = int64(*after) - int64(*before)
		}
	}
	return protocol.TimerTokens{OutputTokens: output, ContextDelta: delta}
}

// PageTimer is the timing pair of one display page.
type PageTimer struct {
	Duration *uint64
	Tokens   protocol.TimerTokens
}

// PageTimers returns duration and tokens for every page.
func PageTimers(records []jsontext.Value) ([]PageTimer, error) {
	return pageTimers(records, classificationRecords(records))
}

// pageTimers reads message classifications from metadata. A usage record is the
// same in both slices.
func pageTimers(records, metadata []jsontext.Value) ([]PageTimer, error) {
	ts, err := timings(metadata)
	if err != nil {
		return nil, err
	}
	var before *uint64
	scanned := 0
	var out []PageTimer
	for _, span := range PageBounds(metadata) {
		if value, ok := lastPromptTokens(metadata[scanned:span.start]); ok {
			copy := value
			before = &copy
		} else {
			previous := before
			before = previous
		}
		scanned = span.start
		if span.detached {
			out = append(out, PageTimer{})
			continue
		}
		promptID := uint64(span.start) + 1
		var duration *uint64
		if value, ok := ts[promptID]; ok {
			copy := value
			duration = &copy
		}
		out = append(out, PageTimer{Duration: duration, Tokens: spanTokens(before, metadata[span.start:span.end])})
	}
	return out, nil
}

type checkpointRecord struct {
	protocol.Closed
	Type           string            `json:"type"`
	Through        uint64            `json:"through"`
	ActiveFrom     uint64            `json:"active_from"`
	Summary        string            `json:"summary"`
	PreservedUsers *[]models.Message `json:"preserved_users" wire:"default"`
	ContextTokens  *uint64           `json:"context_tokens" wire:"default"`
}

type checkpoint struct {
	through        uint64
	activeFrom     int
	summary        string
	preservedUsers []models.Message
	position       int
}

var errInvalidCheckpoint = errors.New("invalid context checkpoint; original journal retained")

func invalidCheckpoint() error { return errInvalidCheckpoint }

func imagesAreJournalSubset(preserved, journal []models.ImagePart) bool {
	index := 0
	for _, image := range preserved {
		found := false
		for index < len(journal) {
			candidate := journal[index]
			index++
			if imageEqual(candidate, image) {
				found = true
				break
			}
		}
		if !found {
			return false
		}
	}
	return true
}

func lastReset(records []jsontext.Value) (*int, error) {
	var reset *int
	for position, record := range records {
		if recordKind(record) != "context_checkpoint_reset" {
			continue
		}
		o, ok := parseObject(record)
		through, throughOK := recordUint(record, "through")
		if !ok || len(o) != 2 || !throughOK || through != uint64(position) {
			return nil, errors.New("invalid context checkpoint reset")
		}
		value := position
		reset = &value
	}
	return reset, nil
}

func retainedSuffixMatches(records []jsontext.Value, prompts []uint64, start int, through, activeFrom uint64) bool {
	var retainedRole string
	switch {
	case recordKind(records[start]) == "continuation":
		retainedRole = "user"
	case recordKind(records[start]) == "message":
		retainedRole = recordRole(records[start])
	}
	nth := 0
	if retainedRole != "user" {
		nth = 1
	}
	var previousPage uint64
	count := 0
	for i := len(prompts) - 1; i >= 0; i-- {
		if prompts[i] >= activeFrom {
			continue
		}
		if count == nth {
			previousPage = prompts[i]
			break
		}
		count++
	}
	return previousPage == through && (retainedRole == "assistant" || retainedRole == "user")
}

type replayState struct {
	expected []models.Message
	legacy   []models.Message
	prefix   []models.Message
	suffix   []models.Message
}

func (r *replayState) user(message models.Message) {
	r.legacy = append(r.legacy, message)
	r.expected = append(r.expected, message)
}

func appendSteeringText(message *models.Message, text string) {
	message.Text += "\n\n[Additional input from the user during this interaction]\n" + text
}

func (r *replayState) steer(text string) error {
	if len(r.expected) == 0 {
		return invalidCheckpoint()
	}
	last := &r.expected[len(r.expected)-1]
	appendSteeringText(last, text)
	if len(r.legacy) > 0 {
		last := &r.legacy[len(r.legacy)-1]
		appendSteeringText(last, text)
	}
	return nil
}

func clearSessionImages(message *models.Message) {
	for i := range message.Images {
		if source := message.Images[i].Source; source != nil && strings.HasPrefix(*source, SessionImagePrefix) {
			message.Images[i].Data = ""
		}
	}
}

func imageEqual(a, b models.ImagePart) bool {
	if a.MediaType != b.MediaType || a.Data != b.Data {
		return false
	}
	if (a.Source == nil) != (b.Source == nil) {
		return false
	}
	return a.Source == nil || *a.Source == *b.Source
}

func modelMessagesEqual(a, b models.Message) bool {
	if a.Role != b.Role || a.Text != b.Text || a.IsError != b.IsError ||
		(a.ToolCallID == nil) != (b.ToolCallID == nil) ||
		(a.ToolCallID != nil && *a.ToolCallID != *b.ToolCallID) ||
		len(a.ToolCalls) != len(b.ToolCalls) || len(a.Images) != len(b.Images) {
		return false
	}
	for i := range a.ToolCalls {
		if a.ToolCalls[i].ID != b.ToolCalls[i].ID || a.ToolCalls[i].Name != b.ToolCalls[i].Name ||
			string(a.ToolCalls[i].Arguments) != string(b.ToolCalls[i].Arguments) {
			return false
		}
	}
	for i := range a.Images {
		if !imageEqual(a.Images[i], b.Images[i]) {
			return false
		}
	}
	// An absent field and null are the same value.
	data := func(value jsontext.Value) string {
		if value.Kind() == 'n' {
			return ""
		}
		return string(value)
	}
	return data(a.ProviderData) == data(b.ProviderData)
}

func (r *replayState) accepts(users []models.Message) bool {
	for i := range users {
		clearSessionImages(&users[i])
	}
	for i := range r.expected {
		clearSessionImages(&r.expected[i])
	}
	for i := range r.legacy {
		clearSessionImages(&r.legacy[i])
	}
	matches := func(expected []models.Message) bool {
		if len(users) != len(expected) {
			return false
		}
		for i, user := range users {
			original := expected[i]
			candidate := original
			candidate.Images = user.Images
			if !modelMessagesEqual(candidate, user) || !imagesAreJournalSubset(user.Images, original.Images) {
				return false
			}
		}
		return true
	}
	return (matches(r.expected) || matches(r.legacy)) &&
		agent.CompleteContextGroups(r.suffix) && agent.CompleteContextGroups(r.prefix)
}

func matchesKind(kind string, kinds ...string) bool {
	for _, candidate := range kinds {
		if kind == candidate {
			return true
		}
	}
	return false
}

func recordIsStub(record jsontext.Value) bool {
	return agent.IsArchived(record) || agent.ReadHeader(record).Stub
}

func archivedFieldsValue(record jsontext.Value) []jsontext.Value {
	if record.Kind() != '[' {
		return nil
	}
	items, ok := parseArray(record)
	if !ok || len(items) == 0 {
		return nil
	}
	tag, ok := valueInt(items[0])
	if !ok || tag != agent.ArchivedTag {
		return nil
	}
	return items
}

// errMissingMessage reports a message record without its message.
var errMissingMessage = errors.New("missing field `message`")

// originalUser validates an archived user message against its original record.
func originalUser(parsed *parsedRecords, index int, archive *ArchiveReader) (models.Message, error) {
	if parsed.isStub(index) {
		if archive == nil {
			return models.Message{}, errors.New("archived user validation requires the journal reader")
		}
		return parsed.original(index, archive, invalidCheckpoint())
	}
	message, present, err := parsed.message(index)
	if !present {
		return models.Message{}, errMissingMessage
	}
	return message, err
}

func recordMessageOf(parsed *parsedRecords, index int) (models.Message, bool, error) {
	record, kind := parsed.records[index], parsed.kind(index)
	if kind == "continuation" {
		message, err := agent.ContinuationMessage(record)
		return message, true, err
	}
	if matchesKind(kind, "message", "tool_outcome") {
		message, ok := parsed.sessionMessage(index)
		if !ok {
			return models.Message{}, false, errors.New("invalid message")
		}
		return message, true, nil
	}
	if kind == "tool_reconciliation" {
		message, err := recoveryMessage(record)
		return message, true, err
	}
	return models.Message{}, false, nil
}

func pendingSteeringRecord(record jsontext.Value, index int, latest *checkpoint, activeFrom uint64) bool {
	if recordKind(record) != "steering" {
		return false
	}
	prompt, hasPrompt := recordUint(record, "prompt_id")
	if !hasPrompt || prompt >= activeFrom {
		return false
	}
	if latest != nil && index < latest.position && prompt < uint64(latest.activeFrom) {
		return false
	}
	return true
}

func replaySummarized(replay *replayState, parsed *parsedRecords, index int, archive *ArchiveReader) error {
	record := parsed.records[index]
	if parsed.header(index) == (recordHeader{"message", "user"}) {
		message, err := originalUser(parsed, index, archive)
		if err != nil {
			return err
		}
		replay.user(message)
	}
	if agent.IsContinuation(record) {
		message, err := agent.ContinuationMessage(record)
		if err != nil {
			return err
		}
		replay.user(message)
	}
	return nil
}

func replayUsers(parsed *parsedRecords, archive *ArchiveReader, latest *checkpoint, position, start int, activeFrom uint64) (*replayState, error) {
	records := parsed.records
	previousStart := 0
	var fullPrevious []models.Message
	activePrevious := 0
	if latest != nil {
		previousStart = latest.activeFrom - 1
		fullPrevious = append([]models.Message(nil), latest.preservedUsers...)
		activePrevious = agent.ActivePreservedUsers(records, latest.through, uint64(latest.activeFrom), len(latest.preservedUsers))
	}
	from := len(fullPrevious) - min(activePrevious, len(fullPrevious))
	replay := &replayState{
		expected: append([]models.Message(nil), fullPrevious[from:]...),
		legacy:   append([]models.Message(nil), fullPrevious...),
	}
	for index, record := range records[:position] {
		if index >= previousStart && index < start {
			if err := replaySummarized(replay, parsed, index, archive); err != nil {
				return nil, err
			}
		}
		if index >= previousStart && pendingSteeringRecord(record, index, latest, activeFrom) {
			text, _ := recordString(record, "text")
			if err := replay.steer(text); err != nil {
				return nil, err
			}
		}
		message, present, err := recordMessageOf(parsed, index)
		if err != nil {
			return nil, err
		}
		if present {
			if index >= start {
				replay.suffix = append(replay.suffix, message)
			} else {
				replay.prefix = append(replay.prefix, message)
			}
		}
	}
	return replay, nil
}

func validatedCheckpoint(parsed *parsedRecords, record jsontext.Value, archive *ArchiveReader, latest *checkpoint, prompts []uint64, position int) (*checkpoint, error) {
	records := parsed.records
	var entry checkpointRecord
	if err := protocol.Decode(record, &entry); err != nil {
		return nil, errors.New(err.Error())
	}
	recordCut := entry.PreservedUsers != nil
	windowsMatch := false
	if !recordCut {
		for i := 0; i+1 < len(prompts); i++ {
			if prompts[i] == entry.Through && prompts[i+1] == entry.ActiveFrom {
				windowsMatch = true
				break
			}
		}
	}
	if entry.Type != "context_checkpoint" || strings.TrimSpace(entry.Summary) == "" ||
		(!recordCut && !windowsMatch) ||
		(latest != nil && entry.ActiveFrom <= uint64(latest.activeFrom)) {
		return nil, invalidCheckpoint()
	}
	if entry.PreservedUsers != nil {
		if entry.ActiveFrom == 0 {
			return nil, invalidCheckpoint()
		}
		start := int(entry.ActiveFrom - 1)
		if start < 0 || start >= position || entry.Through >= entry.ActiveFrom {
			return nil, invalidCheckpoint()
		}
		if !retainedSuffixMatches(records, prompts, start, entry.Through, entry.ActiveFrom) {
			return nil, invalidCheckpoint()
		}
		replay, err := replayUsers(parsed, archive, latest, position, start, entry.ActiveFrom)
		if err != nil {
			return nil, err
		}
		users := append([]models.Message(nil), (*entry.PreservedUsers)...)
		if !replay.accepts(users) {
			return nil, invalidCheckpoint()
		}
	}
	users := []models.Message{}
	if entry.PreservedUsers != nil {
		users = append(users, (*entry.PreservedUsers)...)
	}
	return &checkpoint{
		through:        entry.Through,
		activeFrom:     int(entry.ActiveFrom),
		summary:        entry.Summary,
		preservedUsers: users,
		position:       position,
	}, nil
}

func checkpointWithMetadata(parsed *parsedRecords, archive *ArchiveReader) (*checkpoint, error) {
	records, metadata := parsed.records, parsed.metadata
	var latest *checkpoint
	reset, err := lastReset(metadata)
	if err != nil {
		return nil, err
	}
	var prompts []uint64
	for position, record := range records {
		header := parsed.header(position)
		if header.kind == "message" && header.role == "user" {
			prompts = append(prompts, uint64(position)+1)
		}
		if header.kind != "context_checkpoint" || (reset != nil && position < *reset) {
			continue
		}
		latest, err = validatedCheckpoint(parsed, record, archive, latest, prompts, position)
		if err != nil {
			return nil, err
		}
	}
	return latest, nil
}

// ValidateMetadata checks display records before trusted reads or mutations.
func ValidateMetadata(records []jsontext.Value) error {
	return ValidateMetadataWithArchive(records, nil)
}

// ValidateMetadataWithArchive also checks archived user messages.
func ValidateMetadataWithArchive(records []jsontext.Value, archive *ArchiveReader) error {
	return validateMetadata(parseSessionRecords(records), archive)
}

func validateMetadata(parsed *parsedRecords, archive *ArchiveReader) error {
	if err := validateNonCheckpointWithMetadata(parsed); err != nil {
		return err
	}
	_, err := checkpointWithMetadata(parsed, archive)
	return err
}

func validateNonCheckpoint(records []jsontext.Value) error {
	return validateNonCheckpointWithMetadata(parseSessionRecords(records))
}

func validateNonCheckpointWithMetadata(parsed *parsedRecords) error {
	records, metadata := parsed.records, parsed.metadata
	if err := branchValidate(records); err != nil {
		return err
	}
	if _, err := inspectParsed(parsed); err != nil {
		return err
	}
	if err := agent.ValidateSteeringRecords(metadata); err != nil {
		return err
	}
	if err := agent.ValidateContinuations(metadata); err != nil {
		return err
	}
	if err := validateBtw(metadata); err != nil {
		return err
	}
	if _, err := withdrawals(metadata); err != nil {
		return err
	}
	if _, err := favorites(metadata); err != nil {
		return err
	}
	if _, err := timings(metadata); err != nil {
		return err
	}
	return nil
}

type withdrawalRecord struct {
	protocol.Closed
	Type     string `json:"type"`
	PromptID uint64 `json:"prompt_id"`
}

func withdrawableAfterPrompt(record jsontext.Value) bool {
	return matchesKind(recordKind(record),
		"interaction_timing", "usage", "provider_failure", "empty_reply", "turn_failure", "btw_message")
}

// CanWithdrawPrompt reports whether a prompt ended before any model or tool effect.
func CanWithdrawPrompt(records []jsontext.Value, promptID uint64, end int) bool {
	if promptID == 0 {
		return false
	}
	index := int(promptID - 1)
	if index < 0 || index >= end || end > len(records) {
		return false
	}
	if recordKind(records[index]) != "message" || recordRole(records[index]) != "user" {
		return false
	}
	for _, record := range records[:end] {
		if recordKind(record) == "prompt_withdrawn" {
			if id, ok := recordUint(record, "prompt_id"); ok && id == promptID {
				return false
			}
		}
	}
	for _, record := range records[index+1 : end] {
		if !withdrawableAfterPrompt(record) {
			return false
		}
	}
	return true
}

func withdrawals(records []jsontext.Value) (map[uint64]bool, error) {
	seen := map[uint64]bool{}
	for index, record := range records {
		if recordKind(record) != "prompt_withdrawn" {
			continue
		}
		var entry withdrawalRecord
		if err := protocol.Decode(record, &entry); err != nil {
			return nil, err
		}
		if entry.Type != "prompt_withdrawn" || !CanWithdrawPrompt(records, entry.PromptID, index) || seen[entry.PromptID] {
			return nil, errors.New("invalid prompt withdrawal")
		}
		seen[entry.PromptID] = true
	}
	return seen, nil
}

// NeedsCheckpointReset reports whether only the checkpoint is unusable.
func NeedsCheckpointReset(records []jsontext.Value, archive *ArchiveReader) (bool, error) {
	return needsReset(parseSessionRecords(records), archive)
}

func needsReset(parsed *parsedRecords, archive *ArchiveReader) (bool, error) {
	records := parsed.records
	if _, err := checkpointWithMetadata(parsed, archive); err == nil {
		return false, nil
	}
	if archive != nil {
		archived := archive.Archived()
		full, err := archive.Read(0, archived)
		if err != nil {
			return false, err
		}
		full = append(full, records[archived:]...)
		return NeedsCheckpointReset(full, nil)
	}
	if err := validateNonCheckpoint(records); err != nil {
		return false, err
	}
	full := append(append([]jsontext.Value{}, records...), mustJSON(map[string]any{"type": "context_checkpoint_reset", "through": len(records)}))
	messages, err := Restore(full)
	if err != nil {
		return false, err
	}
	if !agent.CompleteContextGroups(messages) {
		return false, errors.New("original context contains incomplete tool groups")
	}
	return true, nil
}

// Restore rebuilds the effective model context.
func Restore(records []jsontext.Value) ([]models.Message, error) {
	return RestoreWithArchive(records, nil)
}

func applySteeringRecord(messages []models.Message, record jsontext.Value, index int, cp *checkpoint) error {
	if cp != nil && index < cp.position && len(cp.preservedUsers) > 0 {
		if promptID, ok := recordUint(record, "prompt_id"); ok && promptID < uint64(cp.activeFrom) {
			return nil
		}
	}
	found := -1
	for i := len(messages) - 1; i >= 0; i-- {
		if messages[i].Role == "user" {
			found = i
			break
		}
	}
	if found < 0 {
		return errors.New("steering lacks a current prompt")
	}
	text, ok := recordString(record, "text")
	if !ok {
		return errors.New("invalid steering text")
	}
	appendSteeringText(&messages[found], text)
	return nil
}

// RestoreWithArchive validates archived users while rebuilding context.
func RestoreWithArchive(records []jsontext.Value, archive *ArchiveReader) ([]models.Message, error) {
	return restoreWithMetadata(parseSessionRecords(records), archive)
}

func restoreWithMetadata(parsed *parsedRecords, archive *ArchiveReader) ([]models.Message, error) {
	records, metadata := parsed.records, parsed.metadata
	if err := validateNonCheckpointWithMetadata(parsed); err != nil {
		return nil, err
	}
	withdrawn := withdrawnPrompts(metadata)
	cp, err := checkpointWithMetadata(parsed, archive)
	if err != nil {
		return nil, err
	}
	var messages []models.Message
	if cp != nil {
		summary := models.UserMessage(cp.summary)
		summary.Role = "assistant"
		messages = append(messages, summary)
		for _, user := range cp.preservedUsers {
			messages = append(messages, cloneMessage(user))
		}
	}
	start := 0
	if cp != nil {
		start = cp.activeFrom - 1
	}
	if start < 0 {
		start = 0
	}
	for index := start; index < len(records); index++ {
		record := records[index]
		if withdrawn[uint64(index)+1] {
			continue
		}
		kind := parsed.kind(index)
		if kind == "tool_reconciliation" {
			message, err := recoveryMessage(record)
			if err != nil {
				return nil, err
			}
			messages = append(messages, message)
		}
		if kind == "steering" {
			if err := applySteeringRecord(messages, record, index, cp); err != nil {
				return nil, err
			}
		}
		if matchesKind(kind, "message", "tool_outcome") && parsed.isStub(index) {
			if archive == nil {
				return nil, errors.New("archived message requires the journal reader")
			}
			message, err := parsed.original(index, archive, errors.New("archived message is missing"))
			if err != nil {
				return nil, err
			}
			messages = append(messages, message)
		} else if kind == "continuation" {
			message, err := agent.ContinuationMessage(record)
			if err != nil {
				return nil, err
			}
			messages = append(messages, message)
		} else if matchesKind(kind, "message", "tool_outcome") {
			message, present, err := parsed.message(index)
			if !present {
				return nil, errMissingMessage
			}
			if err != nil {
				return nil, err
			}
			messages = append(messages, message)
		}
	}
	return messages, nil
}

func cloneMessage(message models.Message) models.Message {
	out := message
	out.ToolCalls = append([]models.ToolCall(nil), message.ToolCalls...)
	for i := range out.ToolCalls {
		out.ToolCalls[i].Arguments = append(jsontext.Value(nil), message.ToolCalls[i].Arguments...)
	}
	out.Images = append([]models.ImagePart(nil), message.Images...)
	for i := range out.Images {
		if out.Images[i].Source != nil {
			source := *out.Images[i].Source
			out.Images[i].Source = &source
		}
	}
	if message.ToolCallID != nil {
		id := *message.ToolCallID
		out.ToolCallID = &id
	}
	out.ProviderData = append(jsontext.Value(nil), message.ProviderData...)
	return out
}

// ArchivedEnd is the first record that still belongs to model context.
func ArchivedEnd(records []jsontext.Value) (int, error) {
	return ArchivedEndWithArchive(records, nil)
}

// ArchivedEndWithArchive finds the active boundary with archive validation.
func ArchivedEndWithArchive(records []jsontext.Value, archive *ArchiveReader) (int, error) {
	return archivedEnd(parseSessionRecords(records), archive)
}

func archivedEnd(parsed *parsedRecords, archive *ArchiveReader) (int, error) {
	cp, err := checkpointWithMetadata(parsed, archive)
	if err != nil {
		return 0, err
	}
	if cp == nil {
		return 0, nil
	}
	if cp.activeFrom > 0 {
		return cp.activeFrom - 1, nil
	}
	return 0, nil
}

// IndexPages derives page metadata.
func IndexPages(records []jsontext.Value) []protocol.Page {
	return IndexPagesWithArchive(records, nil)
}

// IndexPagesWithArchive derives page metadata using the archive reader.
func IndexPagesWithArchive(records []jsontext.Value, archive *ArchiveReader) []protocol.Page {
	return indexPagesWithMetadata(parseSessionRecords(records), archive)
}

func indexPagesWithMetadata(parsed *parsedRecords, archive *ArchiveReader) []protocol.Page {
	records, metadata := parsed.records, parsed.metadata
	favorites, _ := favorites(metadata)
	if favorites == nil {
		favorites = map[uint64]bool{}
	}
	cp, _ := checkpointWithMetadata(parsed, archive)
	known := cp != nil
	if !known && len(records) > 0 {
		o, ok := parseObject(records[0])
		if ok {
			if version, ok := objectUint(o, "page_context_version"); ok && version == 1 {
				known = true
			}
		}
	}
	var pages []protocol.Page
	for index, span := range PageBounds(metadata) {
		promptID := uint64(span.start) + 1
		page := protocol.Page{
			Index:    uint(index),
			PromptID: promptID,
			Favorite: favorites[promptID],
			Detached: span.detached,
		}
		if span.detached {
			falseValue := false
			page.Archived = &falseValue
		} else if known {
			archived := cp != nil && promptID <= cp.through
			page.Archived = &archived
		}
		pages = append(pages, page)
	}
	return pages
}
