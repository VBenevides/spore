package harness

// Display pages of a session journal. Reads come from disk, so they are safe
// while a turn writes the journal.

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"slices"
	"sort"
	"strings"
	"syscall"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	pageChunkChars   = 24_000
	pageBlockLimit   = 128
	pagePreviewChars = 12_000
)

// HistoryReader keeps the last parsed journal, so a scroll does not read the
// file again. It is not safe for concurrent use.
type HistoryReader struct {
	// Loaded supplies records that a session holds already. It reports false
	// when the reader must load the journal at path.
	Loaded func(path string) (LoadedJournal, bool)
	kept   *keptJournal
	loads  int // journal loads from disk
}

type journalKey struct {
	session      string
	inode        uint64
	size         int64
	seconds      int64
	nanos        int64
	deviceNumber uint64
}

type keptJournal struct {
	key journalKey
	// disk holds record positions. records and archive are kept only when
	// the positions cannot be read.
	disk    *ArchiveReader
	records []jsontext.Value
	archive *ArchiveReader
	pages   []protocol.Page
	bounds  []pageSpan
	timers  []PageTimer
	index   int // page of pieces, or -1
	pieces  []piece
}

type piece struct {
	text   string
	images []string
}

func (r *HistoryReader) load(stateDir, session string) (*keptJournal, error) {
	info, err := os.Lstat(SessionPath(stateDir, session))
	var key journalKey
	if err == nil {
		if stat, ok := info.Sys().(*syscall.Stat_t); ok {
			key = journalKey{session, stat.Ino, info.Size(), info.ModTime().Unix(), int64(info.ModTime().Nanosecond()), uint64(stat.Dev)}
		}
	}
	if r.kept != nil && key != (journalKey{}) && r.kept.key == key {
		return r.kept, nil
	}
	r.kept = nil
	loads := r.loads
	journal, err := r.records(stateDir, session)
	records, archive := journal.Records, journal.Archive
	borrowed := r.loads == loads
	if err != nil {
		return nil, fmt.Errorf("the session could not be read: %w", err)
	}
	// All passes share one classification, so large bodies are scanned once.
	parsed := parseCached(records, journal.decoded)
	metadata := parsed.metadata
	if err := validateMetadata(parsed, archive); err != nil {
		return nil, fmt.Errorf("invalid display metadata: %w", err)
	}
	timers, err := pageTimers(records, metadata)
	if err != nil {
		return nil, fmt.Errorf("invalid interaction metadata: %w", err)
	}
	r.kept = &keptJournal{key: key, pages: indexPagesWithMetadata(parsed, archive),
		bounds: PageBounds(metadata), timers: timers, index: -1}
	if disk, err := RecordIndex(stateDir, session, len(records)); err == nil {
		r.kept.disk = disk
	} else {
		r.kept.records, r.kept.archive = records, archive
		if borrowed && archive != nil {
			// The session can close its file, so the next read loads again.
			r.kept.key = journalKey{}
		}
	}
	return r.kept, nil
}

func (r *HistoryReader) records(stateDir, session string) (LoadedJournal, error) {
	if r.Loaded != nil {
		if journal, ok := r.Loaded(SessionPath(stateDir, session)); ok {
			return journal, nil
		}
	}
	r.loads++
	records, archive, err := ReadLiveLite(stateDir, session)
	return LoadedJournal{Records: records, Archive: archive}, err
}

// Read renders one chunk of a page. A nil cursor is the latest page.
func (r *HistoryReader) Read(stateDir, session string, cursor *uint, direction int8, offset uint, tail bool) (map[string]any, error) {
	if direction < -1 || direction > 1 || offset > 32*1024*1024 {
		return nil, errors.New("invalid history cursor")
	}
	journal, err := r.load(stateDir, session)
	if err != nil {
		return nil, err
	}
	latest := len(journal.bounds) - 1
	if latest < 0 {
		return nil, errors.New("no interactions yet")
	}
	index := latest
	if cursor != nil {
		index = int(min(*cursor, uint(latest)+2))
	}
	switch direction {
	case -1:
		index = max(index-1, 0)
	case 1:
		index = min(index+1, latest)
	}
	if index > latest {
		return nil, errors.New("interaction does not exist")
	}
	return journal.reply(index, int(offset), tail)
}

// Favorite reads the next favorite page in direction, wrapping around.
func (r *HistoryReader) Favorite(stateDir, session string, promptID *uint64, direction int8) (map[string]any, error) {
	if direction != -1 && direction != 1 {
		return nil, errors.New("favorite direction must be -1 or 1")
	}
	journal, err := r.load(stateDir, session)
	if err != nil {
		return nil, err
	}
	from := -1
	if promptID != nil {
		from = slices.IndexFunc(journal.pages, func(p protocol.Page) bool { return p.PromptID == *promptID })
		if from < 0 {
			return nil, errors.New("unknown prompt identity")
		}
	}
	var favorites []int
	for index, page := range journal.pages {
		if page.Favorite {
			favorites = append(favorites, index)
		}
	}
	if len(favorites) == 0 {
		return nil, errors.New("no favorite pages in this session")
	}
	if direction < 0 {
		slices.Reverse(favorites)
	}
	target := favorites[0]
	for _, index := range favorites {
		if from < 0 || direction > 0 && index > from || direction < 0 && index < from {
			target = index
			break
		}
	}
	reply, err := journal.reply(target, 0, true)
	if err == nil && target == from {
		reply["notice"] = "No other favorite page in this direction."
	}
	return reply, err
}

func (j *keptJournal) pageRecords(start, end int) ([]jsontext.Value, error) {
	if j.disk != nil {
		records, err := j.disk.Read(start, end)
		if err != nil {
			return nil, fmt.Errorf("the archived page could not be read: %w", err)
		}
		return records, nil
	}
	if j.archive == nil || start >= j.archive.Archived() {
		return j.records[start:end], nil
	}
	cut := min(end, j.archive.Archived())
	page, err := j.archive.Read(start, cut)
	if err != nil {
		return nil, fmt.Errorf("the archived page could not be read: %w", err)
	}
	return append(page, j.records[cut:end]...), nil
}

func (j *keptJournal) reply(index, offset int, tail bool) (map[string]any, error) {
	page, span := j.pages[index], j.bounds[index]
	if j.index != index {
		records, err := j.pageRecords(span.start, span.end)
		if err != nil {
			return nil, err
		}
		j.index, j.pieces = index, renderPage(records, page.PromptID, j.timers[index])
	}
	window, err := chunkPieces(j.pieces, offset, tail)
	if err != nil {
		return nil, err
	}
	var previous, next, nextOffset any
	latest := len(j.bounds) - 1
	if index > 0 {
		previous = index - 1
	}
	if index < latest {
		next = index + 1
	}
	if window.more {
		nextOffset = window.start + window.count
	}
	return map[string]any{
		"elapsed_ms": j.timers[index].Duration, "prompt_id": page.PromptID, "total": len(j.pages),
		"favorite": page.Favorite, "archived": page.Archived, "detached": span.detached,
		"index": index, "previous": previous, "next": next, "latest": latest,
		"offset": window.start, "next_offset": nextOffset, "text": window.text.String(), "blocks": window.blocks,
	}, nil
}

type pageWindow struct {
	text         strings.Builder
	blocks       []map[string]any
	count, start int
	more         bool
	// labelBytes is the size of the image labels. The client refuses a page
	// with more than 8192.
	labelBytes int
}

func blockKind(header string) string {
	switch {
	case header == "USER" || header == "USER STEERING":
		return "user"
	case header == "ERROR" || strings.HasPrefix(header, "ERROR "):
		return "error"
	case header == "[request-timer]":
		return "timer"
	case header == "SKILL" || strings.HasPrefix(header, "SKILL "):
		return "skill"
	case header == "THINKING":
		return "thinking"
	case strings.HasPrefix(header, "TOOL"):
		return "tool"
	}
	return "assistant"
}

func chunkPieces(pieces []piece, offset int, tail bool) (*pageWindow, error) {
	remaining := offset
	if tail {
		total := 0
		for _, p := range pieces {
			total += utf8.RuneCountInString(p.text)
		}
		remaining = max(total-pageChunkChars, 0)
	}
	window := &pageWindow{start: remaining, blocks: []map[string]any{}}
	for _, p := range pieces {
		atStart := remaining == 0
		header, _, _ := strings.Cut(p.text, "\n")
		header = strings.TrimSuffix(header, "\r")
		kind := blockKind(header)
		// A timer is not split across chunks.
		if kind == "timer" && remaining == 0 && window.count > 0 &&
			utf8.RuneCountInString(p.text) > pageChunkChars-window.count {
			window.more = true
			break
		}
		var body strings.Builder
		for _, r := range p.text {
			if remaining > 0 {
				remaining--
				continue
			}
			if window.count == pageChunkChars || len(window.blocks) == pageBlockLimit {
				window.more = true
				break
			}
			window.text.WriteRune(r)
			body.WriteRune(r)
			window.count++
		}
		window.push(body.String(), p.images, header, kind, atStart)
		if window.more {
			break
		}
	}
	if remaining > 0 {
		return nil, errors.New("history offset is beyond the page")
	}
	return window, nil
}

func (w *pageWindow) push(body string, images []string, header, kind string, atStart bool) {
	if atStart && !strings.HasPrefix(header, "TOOL ") && !strings.HasPrefix(header, "ERROR ") && !strings.HasPrefix(header, "SKILL ") {
		body = strings.TrimPrefix(body, header+"\n")
	}
	if kind == "skill" {
		body = strings.TrimRight(body, "\n\r")
	}
	if body == "" {
		return
	}
	block := map[string]any{"kind": kind, "text": body}
	for i, image := range images {
		if w.labelBytes += len(image); w.labelBytes > 8192 {
			images = images[:i]
			break
		}
	}
	if len(images) > 0 {
		block["images"] = images
	}
	w.blocks = append(w.blocks, block)
}

// loose reads a journal object. A missing or mistyped member is empty.
type loose map[string]jsontext.Value

func looseObject(value jsontext.Value) loose {
	var object loose
	_ = json.Unmarshal(value, &object, jsontext.AllowInvalidUTF8(true))
	return object
}

func (o loose) text(name string) string {
	var text string
	_ = json.Unmarshal(o[name], &text, jsontext.AllowInvalidUTF8(true))
	return text
}

func (o loose) items(name string) []jsontext.Value {
	var items []jsontext.Value
	_ = json.Unmarshal(o[name], &items, jsontext.AllowInvalidUTF8(true))
	return items
}

type pageLink struct {
	position  int
	arguments jsontext.Value
}

type pageRender struct {
	records  []loose
	calls    map[string][]pageLink
	intents  map[string]int
	outcomes map[string][]int
	promptID uint64
	timer    PageTimer
}

func renderPage(records []jsontext.Value, promptID uint64, timer PageTimer) []piece {
	page := &pageRender{calls: map[string][]pageLink{}, intents: map[string]int{}, outcomes: map[string][]int{},
		promptID: promptID, timer: timer}
	for position, value := range records {
		record := looseObject(value)
		page.records = append(page.records, record)
		for _, raw := range looseObject(record["message"]).items("tool_calls") {
			call := looseObject(raw)
			if id := call.text("id"); id != "" {
				found := page.calls[id]
				if len(found) == 0 || found[len(found)-1].position != position {
					page.calls[id] = append(found, pageLink{position, call["arguments"]})
				}
			}
		}
		id := record.text("id")
		switch record.text("type") {
		case "tool_intent":
			if _, seen := page.intents[id]; !seen && id != "" {
				page.intents[id] = position
			}
		case "tool_outcome":
			page.outcomes[id] = append(page.outcomes[id], position)
		}
	}
	var pieces []piece
	for position := range page.records {
		pieces = append(pieces, page.record(position)...)
	}
	return pieces
}

func textPiece(header, body string) piece { return piece{text: header + "\n" + body + "\n\n"} }

func (p *pageRender) record(position int) []piece {
	record := p.records[position]
	kind := record.text("type")
	if kind == "tool_outcome" {
		if intent, ok := p.intents[record.text("id")]; ok && intent < position {
			return nil
		}
	}
	if message, ok := record["message"]; ok {
		return messagePieces(looseObject(message))
	}
	switch kind {
	case "btw_pending":
		for _, later := range p.records[position+1:] {
			switch later.text("type") {
			case "btw_pending":
				return []piece{textPiece("USER", record.text("prompt"))}
			case "btw_message":
				return nil
			}
		}
		return []piece{textPiece("USER", record.text("prompt"))}
	case "btw_message":
		return []piece{textPiece("USER", record.text("prompt")), textPiece("ASSISTANT", record.text("reply"))}
	case "tool_intent":
		return p.tool(position)
	case "reasoning":
		return []piece{textPiece("THINKING", record.text("text"))}
	case "tool_reconciliation":
		decision, tool := record.text("decision"), record.text("tool_id")
		if decision == "" {
			decision = "unknown"
		}
		if tool == "" {
			tool = "unknown"
		}
		return []piece{textPiece("TOOL RECONCILIATION",
			fmt.Sprintf("User-reported %s for tool %s. No replay.\n%s", decision, tool, record.text("evidence")))}
	case "steering":
		return []piece{textPiece("USER STEERING", record.text("text"))}
	case "continuation":
		return []piece{textPiece("CONTINUATION", record.text("text"))}
	case "interaction_timing":
		var prompt uint64
		if json.Unmarshal(record["prompt_id"], &prompt) == nil && prompt == p.promptID && p.timer.Duration != nil {
			return []piece{textPiece("[request-timer]", protocol.TimerBody(*p.timer.Duration, p.timer.Tokens))}
		}
	}
	return nil
}

func messagePieces(message loose) []piece {
	role := "ASSISTANT"
	switch message.text("role") {
	case "user":
		role = "USER"
	case "tool":
		role = "TOOL RESULT"
	}
	if string(message["is_error"]) == "true" {
		role = "ERROR"
	}
	images, text := messageImages(message), message.text("text")
	if role != "USER" {
		return []piece{{role + "\n" + text + "\n\n", images}}
	}
	pieces := userPieces(text)
	// Attachments belong to the visible user text, not to a skill envelope.
	index := len(pieces) - 1
	for at, p := range pieces {
		if strings.HasPrefix(p.text, "USER\n") {
			index = at
		}
	}
	pieces[index].images = images
	return pieces
}

// tool renders one call with its outcome, when the page has one.
func (p *pageRender) tool(position int) []piece {
	record := p.records[position]
	id, name := record.text("id"), record.text("name")
	if name == "" {
		name = "tool"
	}
	var arguments jsontext.Value
	calls := p.calls[id]
	if at := sort.Search(len(calls), func(i int) bool { return calls[i].position >= position }); at > 0 {
		arguments = calls[at-1].arguments
	}
	var message loose
	status := "running"
	outcomes := p.outcomes[id]
	if at := sort.SearchInts(outcomes, position+1); at < len(outcomes) {
		message = looseObject(p.records[outcomes[at]]["message"])
		status = "completed"
		if string(message["is_error"]) == "true" {
			status = "failed"
		}
	}
	output := message.text("text")
	preview, previewed := "", false
	if arguments != nil && (name == "write" || name == "edit") {
		preview, previewed = protocol.ToolPreview(name, arguments)
	}
	var text string
	if previewed {
		preview = strings.Replace(preview, " · running", " · "+status, 1)
		if ranges, ok := protocol.MatchRanges(output); ok && name == "edit" && status == "completed" {
			preview = protocol.NumberPreview(preview, ranges)
		}
		lead := "TOOL "
		if status == "failed" {
			preview, lead = protocol.AppendErrorOutput(preview, output), "ERROR "
		}
		if count := 0; utf8.RuneCountInString(preview) > pagePreviewChars {
			for cut := range preview {
				if count == pagePreviewChars {
					preview = preview[:cut] + "\n… preview truncated"
					break
				}
				count++
			}
		}
		text = lead + preview + "\n\n"
	} else {
		lead := "TOOL "
		if status == "failed" {
			lead = "ERROR\n"
		}
		if strings.TrimSpace(output) != "" {
			output = protocol.OutputLabel + output
		}
		if input := protocol.ToolInput(name, arguments); input != "" {
			output = input + "\n" + output
		}
		text = fmt.Sprintf("%s%s%s · %s\n%s\n\n", lead, name, protocol.ToolDetail(name, arguments), status, output)
	}
	images := messageImages(message)
	if status == "completed" {
		images = append(images, protocol.ScreenshotPreview(name, message.text("text"))...)
	}
	return []piece{{text, images}}
}

// messageImages returns workspace-relative labels only, never host paths.
func messageImages(message loose) []string {
	var labels []string
	for _, image := range message.items("images") {
		source := looseObject(image).text("source")
		if source == "" || len(source) > 1024 || strings.ContainsFunc(source, unicode.IsControl) ||
			strings.HasPrefix(source, "/") || slices.Contains(strings.Split(source, "/"), "..") {
			continue
		}
		if labels = append(labels, source); len(labels) == models.MaxImagesPerMessage {
			break
		}
	}
	return labels
}

// userPieces splits host-injected skill envelopes from the user text. Tags,
// hashes, and frontmatter never reach a block.
func userPieces(text string) []piece {
	lines := strings.Split(strings.TrimSuffix(text, "\n"), "\n")
	for index := range lines {
		lines[index] = strings.TrimSuffix(lines[index], "\r")
	}
	var pieces []piece
	var remainder []string
	for at := 0; at < len(lines); at++ {
		name := skillEnvelopeName(strings.TrimSpace(lines[at]))
		if name == "" {
			remainder = append(remainder, lines[at])
			continue
		}
		end := slices.IndexFunc(lines[at+1:], func(line string) bool { return strings.TrimSpace(line) == "</skill>" })
		if end < 0 { // an unterminated envelope is ordinary text
			remainder = append(remainder, lines[at:]...)
			break
		}
		pieces = append(pieces, textPiece("SKILL "+name, strings.Trim(strings.Join(lines[at+1:at+1+end], "\n"), "\n")))
		at += end + 1
	}
	if rest := strings.TrimSpace(strings.Join(remainder, "\n")); rest != "" {
		pieces = append(pieces, textPiece("USER", rest))
	}
	if len(pieces) == 0 {
		pieces = []piece{textPiece("USER", text)}
	}
	return pieces
}

func skillEnvelopeName(line string) string {
	if !strings.HasPrefix(line, "<skill ") {
		return ""
	}
	attribute := func(key string) (string, bool) {
		_, rest, found := strings.Cut(line, key+`="`)
		value, _, closed := strings.Cut(rest, `"`)
		for _, pair := range [][2]string{{"&quot;", `"`}, {"&lt;", "<"}, {"&gt;", ">"}, {"&amp;", "&"}} {
			value = strings.ReplaceAll(value, pair[0], pair[1])
		}
		return value, found && closed
	}
	if _, ok := attribute("location"); !ok {
		return ""
	}
	name, _ := attribute("name")
	if name == "" || len(name) > 64 || strings.ContainsFunc(name, func(r rune) bool {
		return (r < 'a' || r > 'z') && (r < 'A' || r > 'Z') && (r < '0' || r > '9') && r != '_' && r != '-'
	}) {
		return ""
	}
	return name
}

// SetFavorite marks a page of the live session. It appends through the journal
// handle, so a running turn does not block it.
func (a *Application) SetFavorite(update protocol.FavoriteUpdate) (map[string]any, error) {
	// An idle session takes the flag at once. A turn merges it at its end.
	defer a.syncIdleSession()
	a.mu.RLock()
	defer a.mu.RUnlock()
	if update.Session != a.sessionID {
		return nil, errors.New("stale favorite session identity")
	}
	records, archive, err := ReadLiveLite(a.config.StateDir, a.sessionID)
	if err != nil {
		return nil, err
	}
	page, err := SetFavoriteWithArchive(handleStore{records, a.session.Handle()}, archive, update.PromptID, update.Favorite)
	if err != nil {
		return nil, err
	}
	return map[string]any{"session_id": a.sessionID, "page": page}, nil
}

// AnswerQuestion delivers an answer and records it in the journal, so a
// resumed session never answers the same question again.
func (a *Application) AnswerQuestion(answer protocol.QuestionAnswer) error {
	defer a.syncIdleSession()
	a.mu.RLock()
	defer a.mu.RUnlock()
	if a.questions == nil {
		return errors.New("questions are not available")
	}
	if records, _, err := ReadLiveLite(a.config.StateDir, a.sessionID); err == nil {
		if _, answered := AnsweredQuestions(records)[answer.QuestionID]; answered {
			return errors.New("question was already answered")
		}
	}
	if err := a.questions.Answer(answer); err != nil {
		return err
	}
	if err := a.session.Handle().Append(QuestionAckRecord(answer.Session, answer.QuestionID)); err != nil {
		fmt.Fprintln(os.Stderr, "spore-server: question acknowledgment was not recorded:", err)
	}
	return nil
}

func (a *Application) syncIdleSession() {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.reservedTurn == "" {
		a.session.SyncExternal()
	}
}

type handleStore struct {
	records []jsontext.Value
	*JournalHandle
}

func (s handleStore) Records() []jsontext.Value { return s.records }
