package harness

// The resume and trash menus. Listing takes no writer lock.

import (
	"bufio"
	"bytes"
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	sessionListPrefixBytes = 64 * 1024
	sessionListTailBytes   = 64 * 1024
	sessionListRows        = 128
	sessionPreviewRunes    = 80
	pageCountCacheLimit    = 512
)

// SessionRow is one entry of the resume or trash menu.
type SessionRow struct {
	ID               string  `json:"id"`
	Workspace        string  `json:"workspace"`
	Path             string  `json:"path"`
	Label            string  `json:"label"`
	Preview          string  `json:"preview"`
	Modified         uint64  `json:"modified"`
	LastMessageAt    *uint64 `json:"last_message_at"`
	LastMessageLocal *string `json:"last_message_local"`
	Messages         int     `json:"messages"`
	Pages            int     `json:"pages"`
	Current          bool    `json:"current"`
	DeletedAt        *uint64 `json:"deleted_at"`
}

// ListSessions lists the sessions of the workspace, newest prompt first. With
// trash it lists the restorable ones, newest deletion first.
func ListSessions(config *Config, current string, trash bool) []SessionRow {
	candidates := sessionCandidates(config.StateDir)
	if trash {
		current, candidates = "", allSessionCandidates(config.StateDir)
	}
	rows := []SessionRow{}
	paths := map[string]string{}
	for _, candidate := range candidates {
		row, ok := pendingSession(config, candidate, trash)
		if ok {
			paths[row.ID] = candidate.Path
			rows = append(rows, row)
		}
	}
	value := func(at *uint64) uint64 {
		if at == nil {
			return 0
		}
		return *at
	}
	slices.SortStableFunc(rows, func(a, b SessionRow) int {
		if trash {
			return cmp.Compare(value(b.DeletedAt), value(a.DeletedAt))
		}
		return cmp.Or(cmp.Compare(value(b.LastMessageAt), value(a.LastMessageAt)), cmp.Compare(b.ID, a.ID))
	})
	// Page counts need the whole journal, so scan only the rows that survive.
	rows = rows[:min(len(rows), sessionListRows)]
	listed := rows[:0]
	for _, row := range rows {
		pages, preview, err := sessionPageCount(paths[row.ID])
		if err != nil {
			continue
		}
		row.Pages, row.Preview, row.Label = pages, preview, cmp.Or(preview, row.ID)
		row.Current = row.ID == current
		listed = append(listed, row)
	}
	return listed
}

func pendingSession(config *Config, candidate SessionCandidate, trash bool) (SessionRow, bool) {
	row := SessionRow{ID: candidate.ID, Workspace: config.Workspace, Path: candidate.Path,
		Modified: uint64(max(candidate.Modified.Unix(), 0))}
	if trash {
		if !trashRestorable(config.StateDir, candidate.ID, time.Now()) {
			return row, false
		}
		if at, err := trashDeletedAt(config.StateDir, candidate.ID); err == nil {
			seconds := uint64(max(at.Unix(), 0))
			row.DeletedAt = &seconds
		}
	}
	prefix, err := readSessionWindow(candidate.Path, sessionListPrefixBytes, false)
	if err != nil {
		return row, false
	}
	header, _, found := bytes.Cut(prefix, []byte("\n"))
	if !found {
		return row, false
	}
	entry, versioned := journalLine(header)
	kind, _ := objectString(entry, "type")
	workspace, _ := objectString(entry, "workspace")
	if !versioned || kind != "session" || workspace != config.Workspace {
		return row, false
	}
	// The header is the first line and is not a message.
	messages, newest := windowSummary(prefix[len(header)+1:], true)
	if tail, err := readSessionWindow(candidate.Path, sessionListTailBytes, true); err == nil {
		// A first message larger than the prefix still shows in the tail.
		tailMessages, tailNewest := windowSummary(tail, messages == 0)
		if messages == 0 {
			messages = tailMessages
		}
		newest = max(newest, tailNewest)
	}
	// An empty session has nothing to resume.
	if messages == 0 && !trash {
		return row, false
	}
	row.Messages = messages
	if newest > 0 {
		local := time.Unix(int64(newest), 0).Format("2006-01-02 15:04:05")
		row.LastMessageAt, row.LastMessageLocal = &newest, &local
	}
	return row, true
}

// journalLine returns the entry of one record. It reports a version 1 envelope.
func journalLine(line []byte) (map[string]jsontext.Value, bool) {
	record, ok := parseObject(jsontext.Value(line))
	if !ok {
		return nil, false
	}
	if entry, wrapped := objectObject(record, "entry"); wrapped {
		return entry, string(record["version"]) == "1"
	}
	return record, false
}

// windowSummary counts messages and finds the newest accepted prompt time.
func windowSummary(window []byte, count bool) (messages int, newest uint64) {
	for {
		line, rest, complete := bytes.Cut(window, []byte("\n"))
		if !complete {
			return messages, newest
		}
		window = rest
		entry, _ := journalLine(line)
		if kind, _ := objectString(entry, "type"); kind != "message" {
			continue
		}
		if count {
			messages++
		}
		message, _ := objectObject(entry, "message")
		if role, _ := objectString(message, "role"); role == "user" {
			var at uint64
			if json.Unmarshal(entry["at"], &at) == nil {
				newest = max(newest, at)
			}
		}
	}
}

func openSessionReadOnly(path string) (*os.File, os.FileInfo, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, nil, err
	}
	info, err := file.Stat()
	if err == nil && !info.Mode().IsRegular() {
		err = errors.New("session is not a regular file")
	}
	if err == nil && info.Mode().Perm()&0o077 != 0 {
		err = errors.New("session permissions must be owner-only")
	}
	if err != nil {
		cleanup.Close(file)
		return nil, nil, err
	}
	return file, info, nil
}

// readSessionWindow reads the first or last limit bytes. A tail drops its
// partial first line.
func readSessionWindow(path string, limit int64, tail bool) ([]byte, error) {
	file, info, err := openSessionReadOnly(path)
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(file)
	start := int64(0)
	if tail {
		start = max(info.Size()-limit, 0)
	}
	data, err := io.ReadAll(io.NewSectionReader(file, start, limit))
	if err != nil {
		return nil, err
	}
	if start > 0 {
		_, data, _ = bytes.Cut(data, []byte("\n"))
	}
	return data, nil
}

type pageCount struct {
	size     int64
	modified time.Time
	pages    int
	preview  string
}

var pageCounts = struct {
	sync.Mutex
	known map[string]pageCount
}{known: map[string]pageCount{}}

// sessionPageCount counts the pages and returns the last prompt preview.
func sessionPageCount(path string) (int, string, error) {
	file, info, err := openSessionReadOnly(path)
	if err != nil {
		return 0, "", err
	}
	defer cleanup.Close(file)
	pageCounts.Lock()
	known, ok := pageCounts.known[path]
	pageCounts.Unlock()
	if ok && known.size == info.Size() && known.modified.Equal(info.ModTime()) {
		return known.pages, known.preview, nil
	}
	reader := bufio.NewReader(io.LimitReader(file, info.Size()))
	pages, preview, detached := 0, "", false
	// A withdrawn prompt has no page. Its number is its record position.
	position, starts := uint64(0), map[uint64]bool{}
	for {
		line, err := reader.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			break // an incomplete final record is ignored
		}
		if err != nil {
			return 0, "", err
		}
		entry, _ := journalLine(bytes.TrimSuffix(line, []byte("\n")))
		if entry == nil {
			continue
		}
		position++
		if record := mustJSON(entry); recordKind(record) == "prompt_withdrawn" {
			if prompt, ok := recordUint(record, "prompt_id"); ok && starts[prompt] {
				delete(starts, prompt)
				pages--
			}
		}
		if kind, _ := objectString(entry, "type"); kind == "message" {
			message, _ := objectObject(entry, "message")
			if role, _ := objectString(message, "role"); role == "user" {
				text, _ := objectString(message, "text")
				taken, _ := takeRunes(text, sessionPreviewRunes)
				preview = strings.Clone(taken)
			}
		}
		if next, start := IsPageStart(mustJSON(entry)); start {
			if !detached || !next {
				pages++
				starts[position] = true
			}
			detached = next
		}
	}
	pageCounts.Lock()
	if len(pageCounts.known) >= pageCountCacheLimit {
		clear(pageCounts.known)
	}
	pageCounts.known[path] = pageCount{info.Size(), info.ModTime(), pages, preview}
	pageCounts.Unlock()
	return pages, preview, nil
}
