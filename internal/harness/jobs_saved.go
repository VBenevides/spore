// Saved job rows and outputs, read without a session writer lock.
package harness

import (
	"cmp"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	maxListedJobSessions = 256
	maxListedJobs        = 1024
	jobLiveTailBytes     = 32 * 1024
)

func privateJobDirectory(path string) bool {
	info, err := os.Lstat(path)
	return err == nil && info.IsDir() && ownedByUser(info)
}

func directoryEntries(path string, limit int) []fs.DirEntry {
	directory, err := os.Open(path)
	if err != nil {
		return nil
	}
	defer cleanup.Close(directory)
	entries, _ := directory.ReadDir(limit)
	return entries
}

// Newest sessions first, bounded.
func jobSessions(root string) []string {
	type session struct {
		id       string
		modified time.Time
	}
	var sessions []session
	for _, entry := range directoryEntries(root, maxListedJobSessions*8) {
		if !entry.IsDir() || !validJobID(entry.Name(), 80) || !privateJobDirectory(filepath.Join(root, entry.Name())) {
			continue
		}
		var modified time.Time
		if info, err := entry.Info(); err == nil {
			modified = info.ModTime()
		}
		sessions = append(sessions, session{entry.Name(), modified})
	}
	slices.SortFunc(sessions, func(a, b session) int {
		return cmp.Or(b.modified.Compare(a.modified), strings.Compare(a.id, b.id))
	})
	var out []string
	for _, session := range sessions[:min(len(sessions), maxListedJobSessions)] {
		out = append(out, session.id)
	}
	return out
}

// Invalid records are skipped, so they do not hide valid jobs.
func savedSessionJobs(root, session string) []protocol.JobEntry {
	var jobs []protocol.JobEntry
	for _, entry := range directoryEntries(root, maxListedJobs) {
		id, isRecord := strings.CutSuffix(entry.Name(), ".json")
		if !isRecord || !entry.Type().IsRegular() || !validJobID(id, 64) {
			continue
		}
		path := filepath.Join(root, entry.Name())
		record, err := readJobFile(path)
		if err != nil || record.SessionID != session || record.ID != id {
			continue
		}
		if record.expired(models.Now()) {
			// Best effort: the owning session may have removed it.
			cleanup.Remove(path)
			continue
		}
		jobs = append(jobs, record.entry())
	}
	return jobs
}

// ListSavedJobs lists the saved jobs of one session, or of all sessions when
// session is nil, newest first.
func ListSavedJobs(stateDir string, session *string) ([]protocol.JobEntry, error) {
	if session != nil && !validJobID(*session, 80) {
		return nil, errors.New("invalid job session identity")
	}
	root := filepath.Join(stateDir, "jobs")
	jobs := []protocol.JobEntry{}
	var sessions []string
	if session != nil {
		sessions = []string{*session}
	} else {
		sessions = jobSessions(root)
	}
	for _, id := range sessions {
		if directory := filepath.Join(root, id); privateJobDirectory(directory) {
			jobs = append(jobs, savedSessionJobs(directory, id)...)
		}
	}
	slices.SortFunc(jobs, func(a, b protocol.JobEntry) int {
		return cmp.Or(cmp.Compare(b.StartedAt, a.StartedAt), strings.Compare(a.ID, b.ID),
			strings.Compare(a.SessionID, b.SessionID))
	})
	return jobs[:min(len(jobs), maxListedJobs)], nil
}

func liveTail(path string) (text string, cut, ok bool) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", false, false
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() {
		return "", false, false
	}
	start := max(info.Size()-jobLiveTailBytes, 0)
	data, err := io.ReadAll(io.NewSectionReader(file, start, jobLiveTailBytes))
	if err != nil {
		return "", false, false
	}
	return strings.ToValidUTF8(string(data), "\uFFFD"), start > 0, true
}

// SavedJob is the saved detail of one job of any session.
type SavedJob struct {
	Job     protocol.JobSummary `json:"job"`
	Command string              `json:"command"`
	// Output is the saved output, the live tail of an unfinished job, or null.
	Output any     `json:"output"`
	Error  *string `json:"error"`
}

// SavedJobOutput reads one job. A job that has no saved output shows what its
// live files hold.
func SavedJobOutput(stateDir, session, id string) (SavedJob, error) {
	if !validJobID(session, 80) || !validJobID(id, 64) {
		return SavedJob{}, errors.New("invalid job identity")
	}
	directory := filepath.Join(stateDir, "jobs", session)
	missing := &fs.PathError{Op: "read", Path: "job", Err: fs.ErrNotExist}
	if !privateJobDirectory(directory) {
		return SavedJob{}, missing
	}
	record, err := readJobFile(filepath.Join(directory, id+".json"))
	if err != nil || record.SessionID != session || record.ID != id || record.expired(models.Now()) {
		return SavedJob{}, missing
	}
	detail := SavedJob{Job: record.summary(false), Command: record.Command, Error: record.Error}
	if record.Output != nil {
		detail.Output = record.Output
		return detail, nil
	}
	base := filepath.Join(directory, "live", id)
	stdout, outCut, hasOut := liveTail(base + ".stdout")
	stderr, errCut, hasErr := liveTail(base + ".stderr")
	if hasOut || hasErr {
		detail.Output = map[string]any{"stdout": stdout, "stderr": stderr, "exit_code": nil,
			"truncated": outCut || errCut, "live": true}
	}
	return detail, nil
}
