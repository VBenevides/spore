package harness

import (
	"bufio"
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	recordLimit         = 2 * 1024 * 1024
	journalLimit        = 64 * 1024 * 1024
	rolloverKeepBytes   = 32 * 1024 * 1024
	journalBufferBytes  = 64 * 1024
	interruptedToolText = "tool call did not complete; its effect is unknown and was not replayed. Verify before retrying."
	pruneNotice         = "\n\n[archived tool output pruned: "
)

type journalRecordWire struct {
	protocol.Closed
	Version uint32         `json:"version"`
	ID      uint64         `json:"id"`
	Parent  *int           `json:"parent" wire:"default"`
	Entry   jsontext.Value `json:"entry"`
}

type journalRecordOut struct {
	Version uint32         `json:"version"`
	ID      uint64         `json:"id"`
	Parent  *int           `json:"parent"`
	Entry   jsontext.Value `json:"entry"`
}

func decodeJournalLine(line []byte) (uint32, uint64, *int, jsontext.Value, error) {
	var wire journalRecordWire
	if err := protocol.Decode(line, &wire); err != nil {
		return 0, 0, nil, nil, err
	}
	return wire.Version, wire.ID, wire.Parent, wire.Entry, nil
}

func parentMatches(parent *int, position int) bool {
	if position == 0 {
		return parent == nil
	}
	return parent != nil && *parent == position
}

func encodeJournalRecord(id int, entry jsontext.Value) ([]byte, error) {
	var parent *int
	if id > 1 {
		value := id - 1
		parent = &value
	}
	data, err := json.Marshal(journalRecordOut{
		Version: 1, ID: uint64(id), Parent: parent, Entry: entry,
	}, jsontext.AllowInvalidUTF8(true), json.Deterministic(true))
	if err != nil {
		return nil, err
	}
	return data, nil
}

func encodeJournalLine(id int, entry jsontext.Value) ([]byte, error) {
	data, err := encodeJournalRecord(id, entry)
	if err != nil {
		return nil, err
	}
	return append(data, '\n'), nil
}

// parseBatchBytes bounds the lines that wait for their decode.
const parseBatchBytes = 1 << 20

type parsedLine struct {
	version uint32
	id      uint64
	parent  *int
	entry   jsontext.Value
	stub    bool
	err     error
}

func parseRecords(read *bufio.Reader) ([]jsontext.Value, uint64, bool, error) {
	var records []jsontext.Value
	var durable uint64
	var lines [][]byte
	var parsed []parsedLine
	for {
		// Read one batch of complete lines, decode them on all cores, and then
		// check them in order.
		lines = lines[:0]
		var end []byte
		var readErr error
		for size := 0; size < parseBatchBytes; {
			line, err := read.ReadBytes('\n')
			if len(line) == 0 || line[len(line)-1] != '\n' || err != nil && err != io.EOF {
				end, readErr = line, err
				break
			}
			lines, size = append(lines, line), size+len(line)
		}
		parsed = append(parsed[:0], make([]parsedLine, len(lines))...)
		forEachIndex(len(lines), func(i int) {
			out := &parsed[i]
			out.version, out.id, out.parent, out.entry, out.err = decodeJournalLine(lines[i][:len(lines[i])-1])
			if out.err == nil {
				out.stub = recordIsStub(out.entry)
			}
		})
		for i, line := range lines {
			result := parsed[i]
			if result.err != nil {
				rest := io.MultiReader(bytes.NewReader(bytes.Join(append(lines[i+1:], end), nil)), read)
				if tornTail(line, rest) {
					return records, durable, false, nil
				}
				return nil, 0, false, result.err
			}
			position := len(records)
			if result.version != 1 || result.id != uint64(position)+1 || !parentMatches(result.parent, position) {
				return nil, 0, false, errors.New("unsupported version or corrupt session chain")
			}
			if result.stub {
				return nil, 0, false, errors.New("archived metadata is not a durable journal entry")
			}
			records = append(records, result.entry)
			durable += uint64(len(line))
		}
		if readErr == nil && end == nil {
			continue // the batch is full
		}
		if readErr != nil && readErr != io.EOF {
			return nil, 0, false, readErr
		}
		// An unfinished last line is not part of the journal.
		return records, durable, len(end) == 0, nil
	}
}

// tornTail reports the damage that a power loss leaves in records that were not
// synced: zero bytes near the end of the file.
func tornTail(line []byte, rest io.Reader) bool {
	if bytes.IndexByte(line, 0) < 0 || len(line) > deferredLimit {
		return false
	}
	tail, err := io.Copy(io.Discard, io.LimitReader(rest, deferredLimit+1))
	return err == nil && int64(len(line))+tail <= deferredLimit
}

func openLive(stateDir, session string) (*os.File, error) {
	path := SessionPath(stateDir, session)
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, rustIOError(err)
	}
	info, err := file.Stat()
	if err != nil {
		return nil, closeAfter(file, rustIOError(err))
	}
	if !info.Mode().IsRegular() {
		return nil, closeAfter(file, errors.New("session is not a regular file"))
	}
	if info.Mode().Perm()&0o077 != 0 {
		return nil, closeAfter(file, errors.New("session permissions must be owner-only"))
	}
	if info.Size() > journalLimit {
		return nil, closeAfter(file, errors.New("session exceeds 64 MiB"))
	}
	return file, nil
}

// ReadLiveRecords reads durable records without taking the writer lock.
func ReadLiveRecords(stateDir, session string) ([]jsontext.Value, error) {
	file, err := openLive(stateDir, session)
	if err != nil {
		return nil, err
	}
	read := bufio.NewReaderSize(io.NewSectionReader(file, 0, journalLimit), journalBufferBytes)
	records, _, _, err := parseRecords(read)
	if err := closeAfter(file, err); err != nil {
		return nil, err
	}
	return records, nil
}

func imageLocation(path string) (string, string, error) {
	base := filepath.Base(path)
	ext := filepath.Ext(base)
	session := strings.TrimSuffix(base, ext)
	if session == "" {
		return "", "", errors.New("session journal has an invalid name")
	}
	parent := filepath.Dir(path)
	if parent == "" {
		return "", "", errors.New("session journal has no parent")
	}
	return session, filepath.Join(parent, session, "images"), nil
}

func replaceExtension(path, extension string) string {
	ext := filepath.Ext(path)
	if ext == "" {
		return path + "." + extension
	}
	return strings.TrimSuffix(path, ext) + "." + extension
}

func syncDirectory(path string) error {
	dir, err := os.Open(path)
	if err != nil {
		return rustIOError(err)
	}
	return closeAfter(dir, rustIOError(dir.Sync()))
}

// reopenForRead opens the journal of file again. A duplicated descriptor would
// share the writer lock and keep it after the writer closes.
func reopenForRead(file *os.File, path string) (*os.File, error) {
	reader, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return nil, rustIOError(err)
	}
	locked, lockedErr := file.Stat()
	opened, openedErr := reader.Stat()
	if lockedErr != nil || openedErr != nil || !os.SameFile(locked, opened) {
		return nil, closeAfter(reader, errors.New("journal changed during idle archive update"))
	}
	return reader, nil
}

func tryLock(file *os.File) error {
	if err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		return rustIOError(err)
	}
	return nil
}

func loadLite(path string, file *os.File, wanted bool, cache *decodeCache) ([]jsontext.Value, uint64, bool, *ArchiveReader, bool, error) {
	if !wanted {
		return nil, 0, false, nil, false, nil
	}
	reader, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return nil, 0, false, nil, false, nil
	}
	locked, err := file.Stat()
	if err != nil {
		return nil, 0, false, nil, false, closeAfter(reader, rustIOError(err))
	}
	opened, err := reader.Stat()
	if err != nil {
		return nil, 0, false, nil, false, closeAfter(reader, rustIOError(err))
	}
	if !os.SameFile(locked, opened) {
		return nil, 0, false, nil, false, closeAfter(reader, nil)
	}
	plan, ok := scanPlan(bufio.NewReaderSize(io.NewSectionReader(reader, 0, locked.Size()), journalBufferBytes))
	if !ok {
		return nil, 0, false, nil, false, closeAfter(reader, nil)
	}
	sessionName, images, err := imageLocation(path)
	if err != nil {
		return nil, 0, false, nil, false, closeAfter(reader, err)
	}
	lite, err := parseArchive(bufio.NewReaderSize(io.NewSectionReader(file, 0, locked.Size()), journalBufferBytes), plan, images, sessionName, cache)
	if err != nil {
		return nil, 0, false, nil, false, closeAfter(reader, nil)
	}
	if len(lite.offsets) > plan.boundary+1 {
		lite.offsets = lite.offsets[:plan.boundary+1]
	}
	archive := newArchiveReader(reader, lite.offsets)
	parsed := parseCached(lite.records, cache)
	usable := len(lite.records) > plan.boundary && validateMetadata(parsed, archive) == nil
	if usable {
		if plan.kind == archiveCheckpoint {
			end, err := archivedEnd(parsed, archive)
			usable = err == nil && end == plan.boundary
		}
	}
	if !usable {
		return nil, 0, false, nil, false, closeAfter(reader, nil)
	}
	return lite.records, lite.durable, lite.complete, archive, true, nil
}

// ReadLiveLite returns archived records as stubs with a reader for originals.
func ReadLiveLite(stateDir, session string) ([]jsontext.Value, *ArchiveReader, error) {
	file, err := openLive(stateDir, session)
	if err != nil {
		return nil, nil, err
	}
	info, err := file.Stat()
	if err != nil {
		return nil, nil, closeAfter(file, rustIOError(err))
	}
	if info.Size() >= minJournalBytes {
		plan, ok := scanPlan(bufio.NewReaderSize(io.NewSectionReader(file, 0, info.Size()), journalBufferBytes))
		if ok {
			path := SessionPath(stateDir, session)
			sessionName, images, err := imageLocation(path)
			if err == nil {
				lite, parseErr := parseArchive(bufio.NewReaderSize(io.NewSectionReader(file, 0, info.Size()), journalBufferBytes), plan, images, sessionName, nil)
				if parseErr == nil && len(lite.records) > plan.boundary {
					if len(lite.offsets) > plan.boundary+1 {
						lite.offsets = lite.offsets[:plan.boundary+1]
					}
					archive := newArchiveReader(file, lite.offsets)
					valid := false
					if plan.kind == archiveCheckpoint {
						end, err := ArchivedEndWithArchive(lite.records, archive)
						valid = err == nil && end == plan.boundary
					} else {
						valid = ValidateMetadataWithArchive(lite.records, archive) == nil
					}
					if valid {
						return lite.records, archive, nil
					}
				}
			}
		}
	}
	read := bufio.NewReaderSize(io.NewSectionReader(file, 0, info.Size()), journalBufferBytes)
	records, _, _, err := parseRecords(read)
	if err := closeAfter(file, err); err != nil {
		return nil, nil, err
	}
	return records, nil, nil
}

// RecordIndex finds where the first count records start.
func RecordIndex(stateDir, session string, count int) (*ArchiveReader, error) {
	file, err := openLive(stateDir, session)
	if err != nil {
		return nil, err
	}
	offsets := make([]uint64, 0, count+1)
	offsets = append(offsets, 0)
	info, err := file.Stat()
	if err != nil {
		return nil, closeAfter(file, rustIOError(err))
	}
	reader := bufio.NewReaderSize(io.NewSectionReader(file, 0, info.Size()), journalBufferBytes)
	var position uint64
	for len(offsets) <= count {
		chunk, err := reader.ReadSlice('\n')
		if len(chunk) > 0 {
			for i, b := range chunk {
				if b == '\n' && len(offsets) <= count {
					offsets = append(offsets, position+uint64(i)+1)
				}
			}
			position += uint64(len(chunk))
		}
		if err != nil {
			if errors.Is(err, io.EOF) || errors.Is(err, bufio.ErrBufferFull) && len(chunk) == 0 {
				return nil, closeAfter(file, errors.New("journal holds fewer records than expected"))
			}
			if !errors.Is(err, bufio.ErrBufferFull) {
				return nil, closeAfter(file, err)
			}
		}
	}
	archive := newArchiveReader(file, offsets)
	return archive, nil
}

// rolloverRecords computes the replacement records.
func rolloverRecords(records []jsontext.Value) []jsontext.Value {
	keepStart := rolloverStart(records)
	keptPrompts := map[uint64]bool{}
	for index := keepStart; index < len(records); index++ {
		if _, ok := IsPageStart(records[index]); ok {
			keptPrompts[uint64(index)+1] = true
		}
	}
	replacement := make([]jsontext.Value, len(records))
	for index, record := range records {
		kind := recordKind(record)
		if index == 0 && kind == "session" {
			o, ok := parseObject(record)
			if !ok {
				replacement[index] = cloneValue(record)
				continue
			}
			delete(o, "branch_record_count")
			delete(o, "branch_ready")
			replacement[index] = mustJSON(o)
			continue
		}
		recent := index >= keepStart
		if survivesRollover(record, kind, recent, keptPrompts) {
			replacement[index] = cloneValue(record)
		} else {
			replacement[index] = jsontext.Value(`{"type":"rollover"}`)
		}
	}
	return replacement
}

func rolloverStart(records []jsontext.Value) int {
	starts := []int{}
	for index := 1; index < len(records); index++ {
		if _, ok := IsPageStart(records[index]); ok {
			starts = append(starts, index)
		}
	}
	keepStart := len(records)
	var keptBytes uint64
	for position := len(starts) - 1; position >= 0; position-- {
		start := starts[position]
		end := len(records)
		if position+1 < len(starts) {
			end = starts[position+1]
		}
		var size uint64
		for _, record := range records[start:end] {
			data, err := protocol.Canonical(record)
			if err != nil {
				data = record
			}
			size = saturatingAdd(size, uint64(len(data))+96)
		}
		if saturatingAdd(keptBytes, size) > rolloverKeepBytes {
			break
		}
		keptBytes = saturatingAdd(keptBytes, size)
		keepStart = start
	}
	return keepStart
}

func survivesRollover(record jsontext.Value, kind string, recent bool, keptPrompts map[uint64]bool) bool {
	if kind == "model" || kind == "thinking" || kind == "mode" || kind == "yolo" {
		return true
	}
	if !recent {
		return false
	}
	switch kind {
	case "context_checkpoint", "context_checkpoint_reset", "pi_session", "branch_ready":
		return false
	case "interaction_timing", "page_favorite", "prompt_withdrawn", "steering":
		id, ok := recordUint(record, "prompt_id")
		return ok && keptPrompts[id]
	}
	return true
}

func replaceRolloverFile(path string, records []jsontext.Value, incoming uint64) (*os.File, error) {
	temporary := replaceExtension(path, "jsonl.rollover")
	if err := os.Remove(temporary); err != nil && !os.IsNotExist(err) {
		return nil, rustIOError(err)
	}
	file, err := os.OpenFile(temporary, os.O_RDWR|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, rustIOError(err)
	}
	if err := tryLock(file); err != nil {
		return nil, discardReplacement(temporary, file, err)
	}
	var total uint64
	var encoded bytes.Buffer
	for index, entry := range records {
		line, err := encodeJournalLine(index+1, entry)
		if err != nil {
			return nil, discardReplacement(temporary, file, err)
		}
		encoded.Write(line)
		total += uint64(len(line))
	}
	if _, err := file.Write(encoded.Bytes()); err != nil {
		return nil, discardReplacement(temporary, file, rustIOError(err))
	}
	if err := file.Sync(); err != nil {
		return nil, discardReplacement(temporary, file, rustIOError(err))
	}
	if saturatingAdd(total, incoming) > journalLimit {
		return nil, discardReplacement(temporary, file, errors.New("session remains above 64 MiB after rollover"))
	}
	if err := os.Rename(temporary, path); err != nil {
		return nil, discardReplacement(temporary, file, rustIOError(err))
	}
	if err := syncDirectory(filepath.Dir(path)); err != nil {
		return nil, closeAfter(file, err)
	}
	return file, nil
}

type journalWriter struct {
	file            *os.File
	path            string
	nextID          int
	poisoned        bool
	external        []jsontext.Value
	rolloverRecords []jsontext.Value
	hasRollover     bool
	closed          bool
	deferred        int // open DeferSync scopes
	unsynced        int // bytes written after the last sync
	// seen is the journal file that the owner records cover, or nil.
	seen os.FileInfo
	mu   sync.Mutex
}

// deferredLimit bounds the records that wait for a sync, and so the tail that
// a power loss can damage.
const deferredLimit = 256 * 1024

func (w *journalWriter) encode(entry jsontext.Value) ([]byte, error) {
	return encodeJournalLine(w.nextID, entry)
}

func (w *journalWriter) sync() error {
	defer protocol.Trace(protocol.TraceJournalSync)()
	if err := syscall.Fdatasync(int(w.file.Fd())); err != nil {
		w.poisoned = true
		return rustIOError(err)
	}
	w.unsynced = 0
	return nil
}

// flush makes each written record durable.
func (w *journalWriter) flush() error {
	if w.poisoned {
		return errors.New("session write previously failed; reopen before continuing")
	}
	if w.unsynced == 0 {
		return nil
	}
	return w.sync()
}

// covers reports whether info is the journal that the owner records hold.
func (w *journalWriter) covers(info os.FileInfo) bool {
	return w.seen != nil && os.SameFile(w.seen, info) && w.seen.Size() == info.Size() &&
		w.seen.ModTime().Equal(info.ModTime())
}

// write appends one record. Inside a DeferSync scope the sync can wait.
func (w *journalWriter) write(entry jsontext.Value) error {
	if err := w.writeUnsynced(entry); err != nil {
		return err
	}
	if w.deferred > 0 && w.unsynced <= deferredLimit {
		return nil
	}
	return w.sync()
}

func (w *journalWriter) rolloverOnDisk(incoming int) error {
	if w.path == "" {
		return errors.New("session journal has no path")
	}
	info, err := w.file.Stat()
	if err != nil {
		return rustIOError(err)
	}
	records, _, complete, err := parseRecords(bufio.NewReaderSize(io.NewSectionReader(w.file, 0, info.Size()), journalBufferBytes))
	if err != nil {
		return err
	}
	if !complete {
		return errors.New("journal ends with a partial record")
	}
	replacement := rolloverRecords(records)
	file, err := replaceRolloverFile(w.path, replacement, uint64(incoming))
	if err != nil {
		// A failed directory sync may follow a successful rename. Never
		// continue writing through the old, potentially unlinked handle.
		w.poisoned = true
		return err
	}
	closeErr := closeAfter(w.file, nil)
	w.file = file
	w.nextID = len(replacement) + 1
	w.poisoned = closeErr != nil
	w.unsynced = 0
	w.external = nil
	w.rolloverRecords = replacement
	w.hasRollover = true
	return closeErr
}

func (w *journalWriter) writeUnsynced(entry jsontext.Value) error {
	if recordIsStub(entry) {
		return errors.New("archived metadata is not a durable journal entry")
	}
	if w.poisoned {
		return errors.New("session write previously failed; reopen before continuing")
	}
	encoded, err := w.encode(entry)
	if err != nil {
		return err
	}
	if len(encoded) > recordLimit {
		return errors.New("session record exceeds 2 MiB")
	}
	info, err := w.file.Stat()
	if err != nil {
		return rustIOError(err)
	}
	covered := w.covers(info)
	if uint64(info.Size())+uint64(len(encoded)) > journalLimit {
		covered = false
		if w.path == "" {
			return errors.New("session journal exceeds 64 MiB")
		}
		if err := w.rolloverOnDisk(len(encoded)); err != nil {
			return err
		}
	}
	n, err := w.file.Write(encoded)
	w.seen = nil
	if covered && err == nil && n == len(encoded) {
		// The file must hold this record and nothing else that is new.
		if after, statErr := w.file.Stat(); statErr == nil && after.Size() == info.Size()+int64(n) {
			w.seen = after
		}
	}
	if err != nil || n != len(encoded) {
		w.poisoned = true
		if err != nil {
			return rustIOError(err)
		}
		return errors.New("short write")
	}
	w.nextID++
	w.unsynced += len(encoded)
	if w.hasRollover {
		w.rolloverRecords = append(w.rolloverRecords, cloneValue(entry))
	}
	return nil
}

// JournalHandle appends while another owner holds the session.
type JournalHandle struct {
	shared *journalWriter
}

// Handle returns a non-owning writer for the journal.
func (s *Session) Handle() *JournalHandle { return &JournalHandle{shared: s.shared} }

// Append writes one non-image record.
func (h *JournalHandle) Append(entry jsontext.Value) error {
	w := h.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.closed {
		return errors.New("session journal is closed")
	}
	// A handle append is durable also while the owner defers its syncs.
	if err := w.writeUnsynced(entry); err != nil {
		return err
	}
	if err := w.sync(); err != nil {
		return err
	}
	if !w.hasRollover {
		w.external = append(w.external, cloneValue(entry))
	}
	return nil
}

// Session is one open journal.
type Session struct {
	shared  *journalWriter
	records []jsontext.Value
	summary sessionSummary
	path    string
	session string
	images  string
	archive *ArchiveReader
	cache   viewCache
	viewMu  sync.Mutex
}

func createReplacement(temporary string) (*os.File, *bufio.Writer, error) {
	if err := os.Remove(temporary); err != nil && !os.IsNotExist(err) {
		return nil, nil, rustIOError(err)
	}
	replacement, err := os.OpenFile(temporary, os.O_RDWR|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, nil, rustIOError(err)
	}
	if err := tryLock(replacement); err != nil {
		return nil, nil, discardReplacement(temporary, replacement, err)
	}
	return replacement, bufio.NewWriterSize(replacement, journalBufferBytes), nil
}

func verifyCanonicalJournal(path string, file *os.File) error {
	opened, err := file.Stat()
	if err != nil {
		return rustIOError(err)
	}
	canonical, err := os.Lstat(path)
	if err != nil {
		return rustIOError(err)
	}
	if !canonical.Mode().IsRegular() || !os.SameFile(opened, canonical) {
		return errors.New("session journal was replaced; reopen it")
	}
	return nil
}

// OpenSession opens and repairs an existing journal.
func OpenSession(path string) (*Session, error) {
	return openSessionWith(path, false, true, false)
}

// OpenSessionActive opens a journal with archived stubs for large sessions.
func OpenSessionActive(path string) (*Session, error) {
	return openSessionWith(path, false, true, true)
}

// CreateNewSession reserves a fresh journal identity atomically.
func CreateNewSession(path string) (*Session, error) {
	return openSessionWith(path, true, true, false)
}

// OpenSessionComplete reads a complete journal without repairing it.
func OpenSessionComplete(path string) (*Session, error) {
	return openSessionWith(path, false, false, false)
}

func openSessionWith(path string, fresh, repair, lite bool) (*Session, error) {
	sessionName, images, err := imageLocation(path)
	if err != nil {
		return nil, err
	}
	flags := os.O_RDWR | syscall.O_NOFOLLOW
	if fresh {
		flags |= os.O_CREATE | os.O_EXCL
	} else if repair {
		flags |= os.O_CREATE
	}
	file, err := os.OpenFile(path, flags, 0o600)
	if err != nil {
		return nil, rustIOError(err)
	}
	if err := tryLock(file); err != nil {
		return nil, closeAfter(file, err)
	}
	if err := verifyCanonicalJournal(path, file); err != nil {
		return nil, closeAfter(file, err)
	}
	info, err := file.Stat()
	if err != nil {
		return nil, closeAfter(file, rustIOError(err))
	}
	if info.Mode().Perm()&0o077 != 0 {
		return nil, closeAfter(file, errors.New("session permissions must be owner-only"))
	}
	if info.Size() > journalLimit {
		return nil, closeAfter(file, errors.New("session exceeds 64 MiB"))
	}
	wanted := lite && !fresh && repair && info.Size() >= minJournalBytes
	// A resume reads its messages several times.
	var decoded *decodeCache
	if lite && !fresh && repair {
		decoded = &decodeCache{}
	}
	records, durableEnd, complete, archive, loaded, loadErr := loadLite(path, file, wanted, decoded)
	if loadErr != nil {
		return nil, closeAfter(file, loadErr)
	}
	if !loaded {
		if decoded != nil {
			*decoded = decodeCache{} // the stubbed reading was not used
		}
		read := bufio.NewReaderSize(io.NewSectionReader(file, 0, info.Size()), journalBufferBytes)
		records, durableEnd, complete, err = parseRecords(read)
		if err != nil {
			return nil, closeAfter(file, err)
		}
	}
	if !repair && !complete {
		return nil, closeAfter(file, errors.New("source journal has an incomplete final record"))
	}
	if !complete {
		if err := file.Truncate(int64(durableEnd)); err != nil {
			return nil, closeAfter(file, rustIOError(err))
		}
		if err := syscall.Fdatasync(int(file.Fd())); err != nil {
			return nil, closeAfter(file, rustIOError(err))
		}
	}
	if _, err := file.Seek(0, io.SeekEnd); err != nil {
		return nil, closeAfter(file, rustIOError(err))
	}
	// The records cover the size that was read, or the size after a repair.
	seen := info
	if !complete {
		seen, _ = file.Stat()
	}
	opened := &Session{
		shared:  &journalWriter{file: file, path: path, nextID: len(records) + 1, seen: seen},
		summary: sessionSummaryFromRecords(records),
		records: records,
		path:    path, session: sessionName, images: images, archive: archive,
	}
	opened.cache.decoded = decoded
	if repair {
		if _, err := opened.RecoverContextCheckpoint(); err != nil {
			return nil, closeAfter(opened, err)
		}
	}
	return opened, nil
}

// Close releases the writer lock.
func (s *Session) Close() error {
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.closed {
		return nil
	}
	w.closed = true
	if w.file != nil {
		var unsaved error
		if !w.poisoned {
			unsaved = w.flush()
		}
		err := w.file.Close()
		w.file = nil
		return errors.Join(unsaved, rustIOError(err))
	}
	return nil
}

// DeferSync lets the next appends share one sync, until the returned function
// runs. That function makes each record durable. A process stop loses no
// record. A power loss can lose the records after the last sync.
func (s *Session) DeferSync() func() error {
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	w.deferred++
	return func() error {
		w.mu.Lock()
		defer w.mu.Unlock()
		w.deferred--
		if w.closed {
			return nil // Close made the records durable
		}
		return w.flush()
	}
}

// Sync makes each appended record durable.
func (s *Session) Sync() error {
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.closed {
		return errors.New("session journal is closed")
	}
	return w.flush()
}

// Path is the journal path.
func (s *Session) Path() string { return s.path }

// SessionID is the journal identity.
func (s *Session) SessionID() string { return s.session }

// ImagesPath is the session image directory.
func (s *Session) ImagesPath() string { return s.images }

// Archive is present when archived records were loaded as stubs.
func (s *Session) Archive() *ArchiveReader { return s.archive }

// merger adopts handle appends into the owner records.
func (s *Session) mergeExternalLocked(w *journalWriter) {
	if w.hasRollover {
		s.records = w.rolloverRecords
		w.hasRollover = false
		w.rolloverRecords = nil
		s.summary = sessionSummaryFromRecords(s.records)
		s.archive = nil
		s.resetView()
	}
	for _, record := range w.external {
		s.summary.observe(record)
	}
	s.records = append(s.records, w.external...)
	w.external = nil
}

func (s *Session) ensureCapacityLocked(w *journalWriter, incoming int) error {
	if w.poisoned {
		return errors.New("session write previously failed; reopen before continuing")
	}
	if incoming > recordLimit {
		return errors.New("session record exceeds 2 MiB")
	}
	info, err := w.file.Stat()
	if err != nil {
		return rustIOError(err)
	}
	if uint64(info.Size())+uint64(incoming) > journalLimit {
		if err := s.rolloverLocked(w, uint64(incoming)); err != nil {
			return err
		}
		info, err = w.file.Stat()
		if err != nil {
			return rustIOError(err)
		}
	}
	if uint64(info.Size())+uint64(incoming) > journalLimit {
		return errors.New("session journal remains above 64 MiB after rollover")
	}
	return nil
}

func (s *Session) rolloverLocked(w *journalWriter, incoming uint64) error {
	replacement := rolloverRecords(s.records)
	file, err := replaceRolloverFile(s.path, replacement, incoming)
	if err != nil {
		w.poisoned = true
		return err
	}
	closeErr := closeAfter(w.file, nil)
	w.file = file
	w.nextID = len(replacement) + 1
	w.poisoned = closeErr != nil
	w.unsynced = 0
	w.hasRollover = false
	w.rolloverRecords = nil
	s.records = replacement
	s.summary = sessionSummaryFromRecords(s.records)
	s.archive = nil
	s.resetView()
	return closeErr
}

// CheckAppend verifies capacity without writing the record.
func (s *Session) CheckAppend(entry jsontext.Value) error {
	if recordIsStub(entry) {
		return errors.New("an archived stub is never written")
	}
	entry, err := stripSessionImages(entry, s.images, s.session)
	if err != nil {
		return err
	}
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	s.mergeExternalLocked(w)
	encoded, err := w.encode(entry)
	if err != nil {
		return err
	}
	return s.ensureCapacityLocked(w, len(encoded))
}

func (s *Session) compactProjections() error {
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.poisoned {
		return errors.New("session write previously failed; reopen before continuing")
	}
	s.mergeExternalLocked(w)
	hasProjection := false
	for _, record := range s.records {
		if recordKind(record) != "pi_session" {
			continue
		}
		if o, ok := parseObject(record); ok {
			if data, ok := objectObject(o, "data"); ok {
				if entries, ok := data["entries"]; ok && entries.Kind() == '[' {
					hasProjection = true
					break
				}
			}
		}
	}
	if !hasProjection {
		return nil
	}
	archived := 0
	if s.archive != nil {
		archived = s.archive.Archived()
	}
	temporary := replaceExtension(s.path, "jsonl.compact")
	replacement, out, err := createReplacement(temporary)
	if err != nil {
		return err
	}
	var archive *ArchiveReader
	discard := func(primary error) error {
		if archive != nil {
			primary = closeAfter(archive.file, primary)
		}
		return discardReplacement(temporary, replacement, primary)
	}
	offsets := make([]uint64, 0, archived+1)
	info, err := w.file.Stat()
	if err != nil {
		return discard(rustIOError(err))
	}
	changed, copyErr := copyCompacted(bufio.NewReaderSize(io.NewSectionReader(w.file, 0, info.Size()), journalBufferBytes), out, archived, &offsets)
	if copyErr != nil {
		return discard(copyErr)
	}
	if err := replacement.Sync(); err != nil {
		return discard(rustIOError(err))
	}
	if !changed {
		return discard(nil)
	}
	if s.archive != nil && len(offsets) != archived+1 {
		return discard(errors.New("journal changed during projection compaction"))
	}
	if s.archive != nil {
		handle, err := os.OpenFile(temporary, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
		if err != nil {
			return discard(rustIOError(err))
		}
		archive = newArchiveReader(handle, offsets)
	}
	if err := os.Rename(temporary, s.path); err != nil {
		return discard(rustIOError(err))
	}
	if err := syncDirectory(filepath.Dir(s.path)); err != nil {
		w.poisoned = true
		if archive != nil {
			err = closeAfter(archive.file, err)
		}
		return closeAfter(replacement, err)
	}
	closeErr := closeAfter(w.file, nil)
	w.file = replacement
	w.poisoned = closeErr != nil
	w.unsynced = 0
	s.archive = archive
	for i := range s.records {
		if compact, ok := projectionCompact(s.records[i]); ok {
			s.records[i] = compact
		}
	}
	s.summary = sessionSummaryFromRecords(s.records)
	s.resetView()
	return closeErr
}

func copyCompacted(read *bufio.Reader, out *bufio.Writer, archived int, offsets *[]uint64) (bool, error) {
	changed := false
	index := 0
	var position uint64
	for {
		line, err := read.ReadBytes('\n')
		if len(line) == 0 && err == io.EOF {
			break
		}
		if len(line) == 0 {
			if err != nil {
				return false, err
			}
			continue
		}
		if line[len(line)-1] != '\n' {
			return false, errors.New("journal ends with a partial record")
		}
		if err != nil && err != io.EOF {
			return false, err
		}
		if index <= archived {
			*offsets = append(*offsets, position)
		}
		index++
		if isProjectionLine(line) {
			version, id, parent, entry, decodeErr := decodeJournalLine(line[:len(line)-1])
			if decodeErr != nil {
				return false, decodeErr
			}
			if compact, ok := projectionCompact(entry); ok {
				data, err := json.Marshal(journalRecordOut{Version: version, ID: id, Parent: parent, Entry: compact}, jsontext.AllowInvalidUTF8(true), json.Deterministic(true))
				if err != nil {
					return false, err
				}
				data = append(data, '\n')
				if _, err := out.Write(data); err != nil {
					return false, err
				}
				position += uint64(len(data))
				changed = true
				continue
			}
		}
		if _, err := out.Write(line); err != nil {
			return false, err
		}
		position += uint64(len(line))
	}
	if err := out.Flush(); err != nil {
		return false, rustIOError(err)
	}
	return changed, nil
}

// AppendBatch appends records with one sync.
func (s *Session) AppendBatch(entries []jsontext.Value) error {
	defer protocol.Trace(protocol.TraceJournalWrite)()
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	s.mergeExternalLocked(w)
	for _, entry := range entries {
		if recordIsStub(entry) {
			return errors.New("an archived stub is never written")
		}
		stripped, err := stripSessionImages(entry, s.images, s.session)
		if err != nil {
			return err
		}
		encoded, err := w.encode(stripped)
		if err != nil {
			return err
		}
		if err := s.ensureCapacityLocked(w, len(encoded)); err != nil {
			return err
		}
		if err := w.writeUnsynced(stripped); err != nil {
			return err
		}
		s.summary.observe(stripped)
		s.records = append(s.records, stripped)
	}
	return w.sync()
}

// UsageTotals reports conversation usage without archive scans.
func (s *Session) UsageTotals() (uint64, uint64, uint64, uint64) { return s.summary.usageTotals() }

// LastContextSize reports the latest measurement or estimate.
func (s *Session) LastContextSize() (tokens uint64, estimated, known bool) {
	return s.summary.lastContextSize()
}

func (s *Session) resetView() {
	s.viewMu.Lock()
	s.cache = viewCache{}
	s.viewMu.Unlock()
}

// ArchiveIdle releases archived bodies at an idle boundary.
func (s *Session) ArchiveIdle() (bool, error) {
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	s.mergeExternalLocked(w)
	var boundary *int
	for i := len(s.records) - 1; i >= 0; i-- {
		record := s.records[i]
		kind := recordKind(record)
		if kind == "context_checkpoint_reset" {
			break
		}
		if kind == "context_checkpoint" {
			if active, ok := recordUint(record, "active_from"); ok && active > 0 {
				value := int(active - 1)
				boundary = &value
			}
			break
		}
	}
	previous := 0
	if s.archive != nil {
		previous = s.archive.Archived()
	}
	if boundary == nil || *boundary <= previous {
		return false, nil
	}
	info, err := w.file.Stat()
	if err != nil {
		return false, rustIOError(err)
	}
	reader := func() *bufio.Reader {
		return bufio.NewReaderSize(io.NewSectionReader(w.file, 0, info.Size()), journalBufferBytes)
	}
	plan, ok := scanPlan(reader())
	if !ok || !plan.isCheckpoint() {
		return false, nil
	}
	if s.archive != nil && s.archive.Archived() >= plan.boundary {
		return false, nil
	}
	lite, err := parseArchive(reader(), plan, "", "", nil)
	if err != nil {
		return false, err
	}
	if !lite.complete || len(lite.records) != len(s.records) {
		return false, errors.New("journal changed during idle archive update")
	}
	if len(lite.offsets) > plan.boundary+1 {
		lite.offsets = lite.offsets[:plan.boundary+1]
	}
	handle, err := reopenForRead(w.file, s.path)
	if err != nil {
		return false, err
	}
	archive := newArchiveReader(handle, lite.offsets)
	if err := ValidateMetadataWithArchive(lite.records, archive); err != nil {
		return false, closeAfter(handle, err)
	}
	end, err := ArchivedEndWithArchive(lite.records, archive)
	if err != nil || end != plan.boundary {
		if err == nil {
			err = errors.New("invalid idle archive boundary")
		}
		return false, closeAfter(handle, err)
	}
	s.summary = sessionSummaryFromRecords(lite.records)
	s.records = lite.records
	s.archive = archive
	s.resetView()
	return true, nil
}

// FullRecords returns every record with archived originals.
func (s *Session) FullRecords() ([]jsontext.Value, error) {
	w := s.shared
	w.mu.Lock()
	if w.hasRollover {
		out := make([]jsontext.Value, len(w.rolloverRecords))
		for i, record := range w.rolloverRecords {
			out[i] = cloneValue(record)
		}
		w.mu.Unlock()
		return out, nil
	}
	w.mu.Unlock()
	if s.archive == nil {
		out := make([]jsontext.Value, len(s.records))
		for i, record := range s.records {
			out[i] = cloneValue(record)
		}
		return out, nil
	}
	archived := s.archive.Archived()
	records, err := s.archive.Read(0, archived)
	if err != nil {
		return nil, err
	}
	for _, record := range s.records[archived:] {
		records = append(records, cloneValue(record))
	}
	return records, nil
}

// RecoverContextCheckpoint ignores only invalid compaction state.
func (s *Session) RecoverContextCheckpoint() (bool, error) {
	s.SyncExternal()
	s.viewMu.Lock()
	needs, err := needsReset(parseCached(s.records, s.cache.decoded), s.archive)
	s.viewMu.Unlock()
	if err != nil {
		return false, err
	}
	if !needs {
		return false, nil
	}
	if s.archive != nil {
		archive := s.archive
		s.archive = nil
		archived := archive.Archived()
		full, err := archive.Read(0, archived)
		if err != nil {
			return false, err
		}
		full = append(full, s.records[archived:]...)
		s.records = full
		s.resetView()
	}
	if err := s.Append(mustJSON(map[string]any{"type": "context_checkpoint_reset", "through": len(s.records)})); err != nil {
		return false, err
	}
	if err := s.Append(agent.ContinuationRecord("Continue the interrupted work using the original conversation. The context checkpoint was invalid and has been ignored. Do not repeat completed tool calls.")); err != nil {
		return false, err
	}
	return true, nil
}

// SyncExternal merges handle records.
func (s *Session) SyncExternal() {
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	s.mergeExternalLocked(w)
}

// LoadedJournal is what an open session holds of its journal.
type LoadedJournal struct {
	Records []jsontext.Value
	Archive *ArchiveReader
	decoded *decodeCache
}

// loadedRecords returns the records of the journal at path when they are equal
// to the file, so that a display read needs no second load. The caller takes
// over the decoded messages of the resume. It does not wait for the writer.
func (s *Session) loadedRecords(path string) (LoadedJournal, bool) {
	w := s.shared
	var none LoadedJournal
	if !w.mu.TryLock() {
		return none, false
	}
	defer w.mu.Unlock()
	if w.closed || w.poisoned || w.hasRollover || w.path != path {
		return none, false
	}
	// A disk read refuses a journal that others can read, so this does too.
	info, err := os.Lstat(path)
	if err != nil || !w.covers(info) || info.Mode().Perm()&0o077 != 0 {
		return none, false
	}
	s.viewMu.Lock()
	defer s.viewMu.Unlock()
	loaded := LoadedJournal{slices.Concat(s.records, w.external), s.archive, s.cache.decoded}
	s.cache.decoded = nil
	return loaded, true
}

// releaseDecoded drops the decoded messages of the resume.
func (s *Session) releaseDecoded() {
	s.viewMu.Lock()
	defer s.viewMu.Unlock()
	s.cache.decoded = nil
}

// History returns the model history of the journal.
func (s *Session) History() ([]models.Message, error) {
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.hasRollover {
		var cache viewCache
		return cache.history(w.rolloverRecords, nil, s.images, s.session)
	}
	s.viewMu.Lock()
	defer s.viewMu.Unlock()
	return s.cache.history(s.records, s.archive, s.images, s.session)
}

// DetachedMessages returns side question and answer pairs.
func (s *Session) DetachedMessages() []models.Message {
	var messages []models.Message
	for _, record := range s.records {
		if recordKind(record) != "btw_message" {
			continue
		}
		prompt, pok := recordString(record, "prompt")
		reply, rok := recordString(record, "reply")
		if !pok || !rok {
			continue
		}
		messages = append(messages, models.UserMessage(prompt), models.AssistantText(reply))
	}
	return messages
}

// RequireCompleteCalls refuses unresolved tool calls.
func (s *Session) RequireCompleteCalls() error {
	s.viewMu.Lock()
	defer s.viewMu.Unlock()
	pending, err := pendingParsed(parseCached(s.records, s.cache.decoded))
	if err != nil {
		return err
	}
	if len(pending) == 0 {
		return nil
	}
	return errors.New("session has incomplete tool calls; effects are uncertain and will not be replayed; inspect the workspace and explicitly reconcile each call or start a new session")
}

func trackArchivedCalls(record jsontext.Value, pending map[string]bool) error {
	if fields := archivedFieldsValue(record); len(fields) > 5 {
		if id, ok := valueString(fields[5]); ok {
			delete(pending, id)
		}
	}
	message, ok := ArchiveMessage(record)
	if !ok {
		return errors.New("invalid archived message")
	}
	for _, call := range message.ToolCalls {
		pending[call.ID] = true
	}
	if message.ToolCallID != nil {
		delete(pending, *message.ToolCallID)
	}
	return nil
}

func trackRecordCalls(kind string, record jsontext.Value, pending map[string]bool) error {
	if kind == "tool_intent" {
		id, ok := recordString(record, "id")
		if !ok {
			return errors.New("invalid tool intent")
		}
		pending[id] = true
	}
	if kind == "tool_outcome" {
		id, ok := recordString(record, "id")
		if !ok {
			return errors.New("invalid tool outcome")
		}
		delete(pending, id)
	}
	if kind == "tool_reconciliation" {
		if id, ok := recordString(record, "tool_id"); ok {
			delete(pending, id)
		}
	}
	return nil
}

func pendingCalls(records []jsontext.Value) (map[string]bool, error) {
	return pendingParsed(parseSessionRecords(records))
}

func pendingParsed(parsed *parsedRecords) (map[string]bool, error) {
	pending := map[string]bool{}
	for index, record := range parsed.records {
		if agent.IsArchived(record) {
			if err := trackArchivedCalls(record, pending); err != nil {
				return nil, err
			}
			continue
		}
		if err := trackRecordCalls(parsed.kind(index), record, pending); err != nil {
			return nil, err
		}
		message, present, err := parsed.message(index)
		if !present {
			continue
		}
		if err != nil {
			return nil, err
		}
		for _, call := range message.ToolCalls {
			pending[call.ID] = true
		}
		if message.ToolCallID != nil {
			delete(pending, *message.ToolCallID)
		}
	}
	return pending, nil
}

func closeInterruptedCalls(messages []models.Message) []models.Message {
	repaired := make([]models.Message, 0, len(messages))
	for index := 0; index < len(messages); index++ {
		message := messages[index]
		calls := append([]models.ToolCall(nil), message.ToolCalls...)
		repaired = append(repaired, message)
		if len(calls) == 0 {
			continue
		}
		answered := map[string]bool{}
		for index+1 < len(messages) && messages[index+1].Role == "tool" {
			index++
			result := messages[index]
			if result.ToolCallID != nil {
				answered[*result.ToolCallID] = true
			}
			repaired = append(repaired, result)
		}
		for _, call := range calls {
			if !answered[call.ID] {
				repaired = append(repaired, models.ToolMessage(call.ID, interruptedToolText, true))
			}
		}
	}
	return repaired
}

// Records implements agent.SessionStore.
func (s *Session) Records() []jsontext.Value { return s.records }

// RecordCount includes archived entries.
func (s *Session) RecordCount() int { return len(s.records) }

// PageCount is the number of transcript pages.
func (s *Session) PageCount() int { return len(PageBounds(s.records)) }

// Append implements agent.SessionStore.
func (s *Session) Append(entry jsontext.Value) error {
	defer protocol.Trace(protocol.TraceJournalWrite)()
	if recordIsStub(entry) {
		return errors.New("an archived stub is never written")
	}
	stripped, err := stripSessionImages(entry, s.images, s.session)
	if err != nil {
		return err
	}
	if recordKind(stripped) == "pi_session" {
		if err := s.compactProjections(); err != nil {
			return err
		}
	}
	w := s.shared
	w.mu.Lock()
	defer w.mu.Unlock()
	s.mergeExternalLocked(w)
	encoded, err := w.encode(stripped)
	if err != nil {
		return err
	}
	if err := s.ensureCapacityLocked(w, len(encoded)); err != nil {
		return err
	}
	if err := w.write(stripped); err != nil {
		return err
	}
	s.summary.observe(stripped)
	s.records = append(s.records, stripped)
	return nil
}

// IdleJournal is a journal locked for maintenance.
type IdleJournal struct {
	file *os.File
	path string
}

// OpenIdleJournal takes the writer lock without waiting.
func OpenIdleJournal(path string) (*IdleJournal, error) {
	file, err := os.OpenFile(path, os.O_RDWR|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return nil, rustIOError(err)
	}
	if err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		return nil, closeAfter(file, nil)
	}
	if err := verifyCanonicalJournal(path, file); err != nil {
		return nil, closeAfter(file, err)
	}
	info, err := file.Stat()
	if err != nil {
		return nil, closeAfter(file, rustIOError(err))
	}
	if !info.Mode().IsRegular() {
		return nil, closeAfter(file, errors.New("session is not a regular file"))
	}
	if info.Mode().Perm()&0o077 != 0 {
		return nil, closeAfter(file, errors.New("session permissions must be owner-only"))
	}
	if info.Size() > journalLimit {
		return nil, closeAfter(file, errors.New("session exceeds 64 MiB"))
	}
	return &IdleJournal{file: file, path: path}, nil
}

func (j *IdleJournal) reader() (*bufio.Reader, int64) {
	info, _ := j.file.Stat()
	size := int64(journalLimit)
	if info != nil {
		size = info.Size()
	}
	return bufio.NewReaderSize(io.NewSectionReader(j.file, 0, size), journalBufferBytes), size
}

// Header returns the first record of the journal.
func (j *IdleJournal) Header() (jsontext.Value, error) {
	reader, _ := j.reader()
	line, err := reader.ReadBytes('\n')
	if len(line) == 0 || line[len(line)-1] != '\n' {
		return nil, nil
	}
	if err != nil && err != io.EOF {
		return nil, err
	}
	_, _, _, entry, decodeErr := decodeJournalLine(line[:len(line)-1])
	if decodeErr != nil {
		return nil, decodeErr
	}
	return entry, nil
}

func prunedBody(text string) (string, *int) {
	at := strings.LastIndex(text, pruneNotice)
	if at < 0 {
		return text, nil
	}
	rest := text[at+len(pruneNotice):]
	rest, ok := strings.CutSuffix(rest, " bytes stored]")
	if !ok {
		return text, nil
	}
	_, storedText, ok := strings.Cut(rest, " of ")
	if !ok {
		return text, nil
	}
	var stored int
	_, err := fmt.Sscanf(storedText, "%d", &stored)
	if err != nil || fmt.Sprintf("%d", stored) != storedText {
		return text, nil
	}
	return text[:at], &stored
}

func prunedText(text string, limit int) (string, uint64, bool) {
	body, stored := prunedBody(text)
	if len(body) <= limit {
		return "", 0, false
	}
	cut := limit
	for cut > 0 && !utf8.RuneStart(body[cut]) {
		cut--
	}
	original := len(body)
	if stored != nil {
		original = *stored
	}
	replacement := fmt.Sprintf("%s%s%d of %d bytes stored]", body[:cut], pruneNotice, cut, original)
	saved := uint64(0)
	if len(text) > len(replacement) {
		saved = uint64(len(text) - len(replacement))
	}
	return replacement, saved, true
}

func (j *IdleJournal) needsPrune(plan archivePlan, limit int) (bool, error) {
	reader, _ := j.reader()
	for index := 0; index < plan.boundary; index++ {
		line, err := reader.ReadBytes('\n')
		if len(line) == 0 {
			break
		}
		if line[len(line)-1] != '\n' {
			break
		}
		if err != nil && err != io.EOF {
			return false, err
		}
		tool := limit > 0 && isToolOutcomeLine(line)
		projection := plan.latestProjection != nil && index < *plan.latestProjection && isProjectionLine(line)
		if !tool && !projection {
			continue
		}
		_, _, _, entry, decodeErr := decodeJournalLine(line[:len(line)-1])
		if decodeErr != nil {
			return false, decodeErr
		}
		if tool {
			o, ok := parseObject(entry)
			if ok {
				if message, ok := objectObject(o, "message"); ok {
					if text, ok := objectString(message, "text"); ok {
						if _, _, changed := prunedText(text, limit); changed {
							return true, nil
						}
					}
				}
			}
		}
		if projection {
			if _, ok := projectionCompact(entry); ok {
				return true, nil
			}
		}
	}
	return false, nil
}

type pruner struct {
	plan    archivePlan
	limit   int
	images  string
	session string
	history *projectionHistory
	pruned  int
}

func (p *pruner) shortenOutput(entry jsontext.Value) (jsontext.Value, bool) {
	o, ok := parseObject(entry)
	if !ok {
		return entry, false
	}
	message, ok := objectObject(o, "message")
	if !ok {
		return entry, false
	}
	text, ok := objectString(message, "text")
	if !ok {
		return entry, false
	}
	replacement, _, changed := prunedText(text, p.limit)
	if !changed {
		return entry, false
	}
	message["text"] = mustJSON(replacement)
	o["message"] = mustJSON(message)
	p.pruned++
	return mustJSON(o), true
}

func (p *pruner) refreshDigest(entry jsontext.Value) (jsontext.Value, error) {
	if p.history == nil {
		return entry, nil
	}
	count, digest, err := p.history.historyDigest(p.images, p.session, nil)
	if err != nil {
		return entry, err
	}
	o, ok := parseObject(entry)
	if !ok {
		return entry, nil
	}
	existingCount, _ := objectUint(o, "history_count")
	existingHash, _ := objectString(o, "history_sha256")
	if existingCount == count && existingHash == digest {
		return entry, nil
	}
	o["history_count"] = mustJSON(count)
	o["history_sha256"] = mustJSON(digest)
	return mustJSON(o), nil
}

func (p *pruner) rewrite(index int, line []byte) (jsontext.Value, bool, error) {
	tool := index < p.plan.boundary && p.limit > 0 && isToolOutcomeLine(line)
	oldProjection := p.plan.latestProjection != nil && index < *p.plan.latestProjection && isProjectionLine(line)
	boundaryProjection := p.plan.kind == archiveProjection && index == p.plan.boundary
	observe := p.history != nil && index < p.plan.boundary
	if !tool && !oldProjection && !boundaryProjection && !observe {
		return nil, false, nil
	}
	_, _, _, entry, err := decodeJournalLine(line[:len(line)-1])
	if err != nil {
		return nil, false, err
	}
	changed := false
	if tool {
		if updated, did := p.shortenOutput(entry); did {
			entry, changed = updated, true
		}
	}
	if oldProjection {
		if compact, ok := projectionCompact(entry); ok {
			entry, changed = compact, true
		}
	}
	if observe {
		if err := p.history.observe(index, entry); err != nil {
			return nil, false, err
		}
	}
	if boundaryProjection {
		updated, err := p.refreshDigest(entry)
		if err != nil {
			return nil, false, err
		}
		if string(updated) != string(entry) {
			changed = true
		}
		entry = updated
	}
	if !changed {
		return nil, false, nil
	}
	return entry, true, nil
}

// PruneArchivedTools shortens archived output and compacts old projections.
func (j *IdleJournal) PruneArchivedTools(limit int) (int, uint64, error) {
	reader, _ := j.reader()
	plan, ok := scanPlan(reader)
	if !ok {
		return 0, 0, nil
	}
	needs, err := j.needsPrune(plan, limit)
	if err != nil {
		return 0, 0, err
	}
	if !needs {
		return 0, 0, nil
	}
	reader, _ = j.reader()
	lite, err := parseArchive(reader, plan, "", "", nil)
	if err != nil {
		return 0, 0, err
	}
	if len(lite.offsets) > plan.boundary+1 {
		lite.offsets = lite.offsets[:plan.boundary+1]
	}
	handle, err := reopenForRead(j.file, j.path)
	if err != nil {
		return 0, 0, err
	}
	archive := newArchiveReader(handle, lite.offsets)
	valid := len(lite.records) > plan.boundary && ValidateMetadataWithArchive(lite.records, archive) == nil
	if valid && plan.kind == archiveCheckpoint {
		end, err := ArchivedEndWithArchive(lite.records, archive)
		valid = err == nil && end == plan.boundary
	}
	var validationErr error
	if !valid {
		validationErr = errors.New("invalid context archive; archived output was not shortened")
	}
	if err := closeAfter(handle, validationErr); err != nil {
		return 0, 0, err
	}
	sessionName, images, err := imageLocation(j.path)
	if err != nil {
		return 0, 0, err
	}
	temporary := replaceExtension(j.path, "jsonl.prune")
	replacement, out, err := createReplacement(temporary)
	if err != nil {
		return 0, 0, err
	}
	var history *projectionHistory
	if plan.kind == archiveProjection {
		history = &projectionHistory{}
	}
	p := &pruner{plan: plan, limit: limit, images: images, session: sessionName, history: history}
	info, err := j.file.Stat()
	if err != nil {
		return 0, 0, discardReplacement(temporary, replacement, rustIOError(err))
	}
	var reader2 = bufio.NewReaderSize(io.NewSectionReader(j.file, 0, info.Size()), journalBufferBytes)
	var saved uint64
	index := 0
	for {
		line, readErr := reader2.ReadBytes('\n')
		if len(line) == 0 && readErr == io.EOF {
			break
		}
		if len(line) == 0 {
			if readErr != nil {
				return 0, 0, discardReplacement(temporary, replacement, readErr)
			}
			continue
		}
		if line[len(line)-1] != '\n' {
			return 0, 0, discardReplacement(temporary, replacement, errors.New("journal ends with a partial record"))
		}
		if readErr != nil && readErr != io.EOF {
			return 0, 0, discardReplacement(temporary, replacement, readErr)
		}
		rewritten, changed, rewriteErr := p.rewrite(index, line)
		if rewriteErr != nil {
			return 0, 0, discardReplacement(temporary, replacement, rewriteErr)
		}
		if changed {
			encoded, err := encodeJournalLine(index+1, rewritten)
			if err != nil {
				return 0, 0, discardReplacement(temporary, replacement, err)
			}
			if _, err := out.Write(encoded); err != nil {
				return 0, 0, discardReplacement(temporary, replacement, rustIOError(err))
			}
			if len(line) > len(encoded) {
				saved = saturatingAdd(saved, uint64(len(line)-len(encoded)))
			}
		} else {
			if _, err := out.Write(line); err != nil {
				return 0, 0, discardReplacement(temporary, replacement, rustIOError(err))
			}
		}
		index++
	}
	if err := out.Flush(); err != nil {
		return 0, 0, discardReplacement(temporary, replacement, rustIOError(err))
	}
	if err := syscall.Fdatasync(int(replacement.Fd())); err != nil {
		return 0, 0, discardReplacement(temporary, replacement, rustIOError(err))
	}
	if err := os.Rename(temporary, j.path); err != nil {
		return 0, 0, discardReplacement(temporary, replacement, rustIOError(err))
	}
	closeErr := closeAfter(j.file, nil)
	j.file = replacement
	syncErr := syncDirectory(filepath.Dir(j.path))
	if closeErr != nil {
		return 0, 0, closeErr
	}
	if syncErr != nil {
		return 0, 0, syncErr
	}
	return p.pruned, saved, nil
}

// Touch updates the idle retention timestamp.
func (j *IdleJournal) Touch() error {
	now := time.Now()
	if err := os.Chtimes(j.path, now, now); err != nil {
		return rustIOError(err)
	}
	return nil
}

// Delete removes the journal while holding its lock.
func (j *IdleJournal) Delete() error {
	return closeAfter(j.file, rustIOError(os.Remove(j.path)))
}

// stripMessageImages blanks session image payloads after validation.
func stripMessageImages(message jsontext.Value, images, session string) (jsontext.Value, error) {
	o, ok := parseObject(message)
	if !ok {
		return message, nil
	}
	partsValue, present := o["images"]
	if !present || partsValue.Kind() != '[' {
		return message, nil
	}
	parts, ok := parseArray(partsValue)
	if !ok {
		return message, nil
	}
	changed := false
	for i, part := range parts {
		image, ok := parseObject(part)
		if !ok {
			continue
		}
		source, ok := objectString(image, "source")
		if !ok || !strings.HasPrefix(source, SessionImagePrefix) {
			continue
		}
		if data, ok := objectString(image, "data"); ok && data == "" {
			continue
		}
		if err := validateSessionImage(images, session, source); err != nil {
			return message, errors.New(err.Error())
		}
		image["data"] = jsontext.Value(`""`)
		parts[i] = mustJSON(image)
		changed = true
	}
	if !changed {
		return message, nil
	}
	o["images"] = mustJSON(parts)
	return mustJSON(o), nil
}

func stripSessionImages(entry jsontext.Value, images, session string) (jsontext.Value, error) {
	o, ok := parseObject(entry)
	if !ok {
		return entry, nil
	}
	changed := false
	if message, present := o["message"]; present {
		updated, err := stripMessageImages(message, images, session)
		if err != nil {
			return entry, err
		}
		if string(updated) != string(message) {
			o["message"] = updated
			changed = true
		}
	}
	if usersValue, present := o["preserved_users"]; present && usersValue.Kind() == '[' {
		users, _ := parseArray(usersValue)
		for i, message := range users {
			updated, err := stripMessageImages(message, images, session)
			if err != nil {
				return entry, err
			}
			if string(updated) != string(message) {
				users[i] = updated
				changed = true
			}
		}
		if changed {
			o["preserved_users"] = mustJSON(users)
		}
	}
	if data, ok := objectObject(o, "data"); ok {
		if entriesValue, present := data["entries"]; present && entriesValue.Kind() == '[' {
			entries, _ := parseArray(entriesValue)
			entriesChanged := false
			for _, entryValue := range entries {
				entryObj, ok := parseObject(entryValue)
				if !ok {
					continue
				}
				messagesValue, present := entryObj["messages"]
				if !present || messagesValue.Kind() != '[' {
					continue
				}
				messages, _ := parseArray(messagesValue)
				messagesChanged := false
				for i, message := range messages {
					updated, err := stripMessageImages(message, images, session)
					if err != nil {
						return entry, err
					}
					if string(updated) != string(message) {
						messages[i] = updated
						messagesChanged = true
					}
				}
				if messagesChanged {
					entryObj["messages"] = mustJSON(messages)
					entryChanged := mustJSON(entryObj)
					for i := range entries {
						if string(entries[i]) == string(entryValue) {
							entries[i] = entryChanged
						}
					}
					entriesChanged = true
				}
			}
			if entriesChanged {
				data["entries"] = mustJSON(entries)
				o["data"] = mustJSON(data)
				changed = true
			}
		}
	}
	if !changed {
		return entry, nil
	}
	return mustJSON(o), nil
}
