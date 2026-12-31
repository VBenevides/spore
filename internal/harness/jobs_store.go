// Durable records of session-owned background jobs.
package harness

import (
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// Job limits.
const (
	maxJobRecords      = 128
	jobRetention       = 24 * 60 * 60 // seconds
	maxJobRecordBytes  = 1_048_576
	maxJobStoreEntries = 256
	// MaxJobTimeoutMS is the job lifetime ceiling of 24 hours.
	MaxJobTimeoutMS = 24 * 60 * 60 * 1000
	// MaxJobWaitMS is the wait ceiling of one hour.
	MaxJobWaitMS = 60 * 60 * 1000
)

// jobIntent is retired metadata. Saved records from older builds carry it, with
// further members that are ignored.
type jobIntent struct {
	Objective string `json:"objective"`
	Workspace string `json:"workspace" wire:"default"`
	OwnerTurn string `json:"owner_turn" wire:"default"`
}

// Retired delivery states of saved records.
const (
	deliveryNone         = "none"
	deliveryPending      = "pending"
	deliveryClaimed      = "claimed"
	deliveryAcknowledged = "acknowledged"
	deliveryPaused       = "paused"
)

type jobRecord struct {
	protocol.Closed
	SessionID      string             `json:"session_id"`
	ID             string             `json:"id"`
	OwnerTurn      string             `json:"owner_turn" wire:"default"`
	Kind           protocol.JobKind   `json:"kind" wire:"default"`
	DependsOn      []string           `json:"depends_on" wire:"default"`
	Command        string             `json:"command"`
	CommandPreview string             `json:"command_preview" wire:"default"`
	TimeoutMS      uint64             `json:"timeout_ms"`
	Status         protocol.JobStatus `json:"status"`
	Sequence       uint64             `json:"sequence"`
	StartedAt      uint64             `json:"started_at" wire:"default"`
	FinishedAt     uint64             `json:"finished_at" wire:"default"`
	Notified       bool               `json:"notified" wire:"default"`
	Intent         *jobIntent         `json:"intent"`
	Delivery       string             `json:"delivery" wire:"default"`
	Event          string             `json:"event" wire:"default"`
	Output         *sandbox.Output    `json:"output"`
	Error          *string            `json:"error"`
}

// live reports a job whose process can still run. A stalled job is live.
func liveJob(status protocol.JobStatus) bool {
	return status == protocol.JobRunning || status == protocol.JobStalled
}

func validJobID(id string, limit int) bool {
	return id != "" && len(id) <= limit && validGoalIdentity(id)
}

func decodeJobRecord(data []byte) (jobRecord, error) {
	var record jobRecord
	if protocol.Decode(data, &record) != nil {
		return jobRecord{}, errors.New("invalid job record; contents were not logged")
	}
	if record.Delivery == "" {
		record.Delivery = deliveryNone
	}
	return record, record.validate()
}

func (r *jobRecord) validate() error {
	status, output, failure := r.Status, r.Output, r.Error
	deadlineValid := r.TimeoutMS >= 1 && r.TimeoutMS <= MaxJobTimeoutMS
	if r.Kind == protocol.KindService {
		deadlineValid = r.TimeoutMS == 0
	}
	switch {
	case !validJobID(r.ID, 64), !validJobID(r.SessionID, 80),
		r.OwnerTurn != "" && !validJobID(r.OwnerTurn, 80),
		r.Command == "", len(r.Command) > 16_384, strings.ContainsRune(r.Command, 0),
		utf8.RuneCountInString(r.CommandPreview) > 160, strings.ContainsRune(r.CommandPreview, 0),
		!deadlineValid,
		liveJob(status) != (r.Sequence == 0),
		status == protocol.JobSucceeded && (failure != nil || output == nil || output.ExitCode != 0),
		status == protocol.JobInterrupted && (output != nil || failure == nil),
		(status == protocol.JobFailed || status == protocol.JobTimedOut || status == protocol.JobCancelled ||
			status == protocol.JobBlocked) && output == nil && failure == nil,
		status == protocol.JobRunning && (output != nil || failure != nil),
		status == protocol.JobStalled && output != nil,
		failure != nil && len(*failure) > 4096,
		output != nil && (len(output.Stdout) > 100_000 || len(output.Stderr) > 104_096),
		!slices.Contains([]string{deliveryNone, deliveryPending, deliveryClaimed, deliveryAcknowledged, deliveryPaused}, r.Delivery):
		return errors.New("invalid job record")
	}
	return nil
}

// expired reports a finished outcome older than the retention window.
func (r *jobRecord) expired(now uint64) bool {
	return !liveJob(r.Status) && now > r.FinishedAt && now-r.FinishedAt > jobRetention
}

// reclaimable marks an announced outcome, which may be evicted early.
func (r *jobRecord) reclaimable() bool { return !liveJob(r.Status) && r.Notified }

func (r *jobRecord) exitCode() *int32 {
	if r.Output == nil {
		return nil
	}
	code := int32(r.Output.ExitCode)
	return &code
}

func (r *jobRecord) summary(cancelled bool) protocol.JobSummary {
	return protocol.JobSummary{
		SessionID: r.SessionID, ID: r.ID, OwnerTurn: r.OwnerTurn, Kind: r.Kind, Status: r.Status,
		Sequence: r.Sequence, ExitCode: r.exitCode(), Truncated: r.Output != nil && r.Output.Truncated,
		CancellationPending: cancelled && liveJob(r.Status),
	}
}

func (r *jobRecord) entry() protocol.JobEntry {
	return protocol.JobEntry{
		SessionID: r.SessionID, ID: r.ID, Kind: r.Kind, Status: r.Status, ExitCode: r.exitCode(),
		Command: r.CommandPreview, StartedAt: r.StartedAt, FinishedAt: r.FinishedAt,
	}
}

type jobStore struct {
	root    string
	lock    *os.File
	durable atomic.Bool // the directory chain is synced
}

func ownedByUser(info fs.FileInfo) bool {
	stat, ok := info.Sys().(*syscall.Stat_t)
	return ok && info.Mode().Perm()&0o077 == 0 && int(stat.Uid) == os.Geteuid()
}

func syncPath(path string) error {
	file, err := os.Open(path)
	if err != nil {
		return err
	}
	return closeAfter(file, file.Sync())
}

func jobDirectory(path string) error {
	if err := os.Mkdir(path, 0o700); err != nil && !errors.Is(err, fs.ErrExist) {
		return err
	}
	info, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !info.IsDir() || !ownedByUser(info) {
		return errors.New("job storage must be an owner-only directory")
	}
	return nil
}

// syncDirectories makes the store directories durable. Only a record needs
// that, so a session without jobs does not wait for it.
func (s *jobStore) syncDirectories() error {
	if s.durable.Load() {
		return nil
	}
	parent := filepath.Dir(s.root)
	for _, directory := range []string{filepath.Dir(parent), parent, s.root} {
		if err := syncPath(directory); err != nil {
			return err
		}
	}
	s.durable.Store(true)
	return nil
}

// A session switch can release the lock a moment late, so retry briefly.
func jobLock(root string) (*os.File, error) {
	file, err := os.OpenFile(filepath.Join(root, "lock"),
		os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0o600)
	if err != nil {
		return nil, err
	}
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() || !ownedByUser(info) {
		return nil, closeAfter(file, errors.New("job lock is not private"))
	}
	deadline := time.Now().Add(time.Second)
	for {
		err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			return file, nil
		}
		if err != syscall.EWOULDBLOCK && err != syscall.EINTR || time.Now().After(deadline) {
			return nil, closeAfter(file, errors.New("job session is locked: "+err.Error()))
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// readJobFile reads one private bounded record file.
func readJobFile(path string) (jobRecord, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return jobRecord{}, err
	}
	info, err := file.Stat()
	if err != nil {
		return jobRecord{}, closeAfter(file, err)
	}
	if !info.Mode().IsRegular() || !ownedByUser(info) || info.Size() > maxJobRecordBytes {
		return jobRecord{}, closeAfter(file, errors.New("job record must be a private bounded file"))
	}
	data, err := io.ReadAll(io.LimitReader(file, maxJobRecordBytes+1))
	if err != nil {
		return jobRecord{}, closeAfter(file, err)
	}
	if len(data) > maxJobRecordBytes {
		return jobRecord{}, closeAfter(file, errors.New("job record exceeds size limit"))
	}
	record, err := decodeJobRecord(data)
	return record, closeAfter(file, err)
}

func openJobStore(stateDir, session string) (*jobStore, []jobRecord, error) {
	if !validJobID(session, 80) {
		return nil, nil, errors.New("invalid job session identity")
	}
	parent := filepath.Join(stateDir, "jobs")
	if err := jobDirectory(parent); err != nil {
		return nil, nil, err
	}
	root := filepath.Join(parent, session)
	if err := jobDirectory(root); err != nil {
		return nil, nil, err
	}
	lock, err := jobLock(root)
	if err != nil {
		return nil, nil, err
	}
	store := &jobStore{root: root, lock: lock}
	records, err := store.records(session)
	if err == nil {
		err = jobDirectory(filepath.Join(root, "live"))
	}
	if err != nil {
		return nil, nil, errors.Join(err, store.close())
	}
	return store, records, nil
}

func (s *jobStore) close() error {
	err := s.lock.Close()
	if errors.Is(err, os.ErrClosed) {
		return nil // Shutdown is idempotent; the writer lock is already released.
	}
	return err
}

func (s *jobStore) records(session string) ([]jobRecord, error) {
	directory, err := os.Open(s.root)
	if err != nil {
		return nil, err
	}
	names, err := directory.Readdirnames(maxJobStoreEntries + 1)
	if err != nil && err != io.EOF {
		return nil, closeAfter(directory, err)
	}
	if err := directory.Close(); err != nil {
		return nil, err
	}
	if len(names) > maxJobStoreEntries {
		return nil, errors.New("job storage entry limit exceeded")
	}
	slices.Sort(names)
	var records []jobRecord
	sequences := map[uint64]bool{}
	for _, name := range names {
		id, isRecord := strings.CutSuffix(name, ".json")
		if !isRecord {
			continue
		}
		if len(records) >= maxJobStoreEntries-1 {
			return nil, errors.New("job count exceeds the storage limit")
		}
		record, err := readJobFile(filepath.Join(s.root, name))
		if err != nil {
			return nil, err
		}
		if record.Sequence != 0 {
			if sequences[record.Sequence] {
				return nil, errors.New("duplicate job completion sequence")
			}
			sequences[record.Sequence] = true
		}
		if record.SessionID != session || record.ID != id {
			return nil, errors.New("job record identity mismatch")
		}
		records = append(records, record)
	}
	return records, nil
}

func (s *jobStore) save(record *jobRecord) (failure error) {
	if err := record.validate(); err != nil {
		return err
	}
	data, err := protocol.Encode(record)
	if err != nil {
		return err
	}
	if len(data) > maxJobRecordBytes {
		return errors.New("job record exceeds size limit")
	}
	if err := s.syncDirectories(); err != nil {
		return err
	}
	temporary, err := os.CreateTemp(s.root, ".job-*")
	if err != nil {
		return err
	}
	path := temporary.Name()
	closed, published := false, false
	defer func() {
		if !closed {
			failure = closeAfter(temporary, failure)
		}
		if !published {
			if err := os.Remove(path); err != nil && !os.IsNotExist(err) && failure == nil {
				failure = err
			}
		}
	}()
	if _, err := temporary.Write(data); err != nil {
		return err
	}
	if err := temporary.Sync(); err != nil {
		return err
	}
	closeErr := temporary.Close()
	closed = true
	if closeErr != nil {
		return closeErr
	}
	if err := os.Rename(path, filepath.Join(s.root, record.ID+".json")); err != nil {
		return err
	}
	published = true
	return syncPath(s.root)
}

// liveBase is the path prefix of the live output files of a job.
func (s *jobStore) liveBase(id string) string { return filepath.Join(s.root, "live", id) }

func (s *jobStore) liveNumber(id, kind string) (uint64, bool) {
	data, err := os.ReadFile(s.liveBase(id) + "." + kind)
	if err != nil {
		return 0, false
	}
	value, err := strconv.ParseUint(strings.TrimSpace(string(data)), 10, 64)
	return value, err == nil
}

// recordedGroup is the process group of a job and its start time, when known.
func (s *jobStore) recordedGroup(id string) (pid int, start *uint64, ok bool) {
	value, ok := s.liveNumber(id, "pid")
	if !ok || value == 0 || value > 1<<31-1 {
		return 0, nil, false
	}
	if ticks, known := s.liveNumber(id, "start"); known {
		start = &ticks
	}
	return int(value), start, true
}

// sameGroup reports that the recorded identifier still names the same process.
func sameGroup(pid int, start *uint64) bool {
	if start == nil {
		return true
	}
	ticks, ok := sandbox.GroupStartTicks(pid)
	return ok && ticks == *start
}

// outputIdle is the time since the live output of a job last changed.
func (s *jobStore) outputIdle(id string) (time.Duration, bool) {
	var newest time.Time
	for _, stream := range []string{"stdout", "stderr"} {
		if info, err := os.Stat(s.liveBase(id) + "." + stream); err == nil && info.ModTime().After(newest) {
			newest = info.ModTime()
		}
	}
	if newest.IsZero() {
		return 0, false
	}
	idle := time.Since(newest)
	return idle, idle >= 0
}

// recordedPorts lists the TCP ports the job group listened on when it stopped.
func (s *jobStore) recordedPorts(id string) []uint16 {
	data, err := os.ReadFile(s.liveBase(id) + ".ports")
	if err != nil {
		return nil
	}
	var ports []uint16
	for _, text := range strings.Split(string(data), ",") {
		if port, err := strconv.ParseUint(strings.TrimSpace(text), 10, 16); err == nil {
			ports = append(ports, uint16(port))
		}
	}
	return ports
}

func (s *jobStore) clearLive(id string) error {
	var failures []error
	for _, kind := range []string{"stdout", "stderr", "ports", "pid", "start"} {
		if err := os.Remove(s.liveBase(id) + "." + kind); err != nil && !errors.Is(err, fs.ErrNotExist) {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}

func (s *jobStore) remove(id string) error {
	if err := s.clearLive(id); err != nil {
		return err
	}
	if err := os.Remove(filepath.Join(s.root, id+".json")); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	return syncPath(s.root)
}

// restore marks unfinished jobs interrupted, without replaying them, and stops
// the process groups that an earlier server recorded.
func (s *jobStore) restore(records []jobRecord) (uint64, error) {
	var sequence uint64
	for _, record := range records {
		sequence = max(sequence, record.Sequence)
	}
	for index := range records {
		record := &records[index]
		if liveJob(record.Status) {
			sequence++
			record.Sequence = sequence
			record.Status = protocol.JobInterrupted
			record.FinishedAt = models.Now()
			message := "server stopped before a durable outcome; job was not replayed"
			record.Error = &message
			if err := s.save(record); err != nil {
				return 0, err
			}
			// A reused identifier belongs to another process and stays.
			if pid, start, ok := s.recordedGroup(record.ID); ok && sameGroup(pid, start) {
				sandbox.StopGroup(pid)
			}
		} else if record.Delivery == deliveryClaimed {
			// A claim is not an acknowledgment, so the event is pending again.
			record.Delivery = deliveryPending
			if err := s.save(record); err != nil {
				return 0, err
			}
		}
	}
	return sequence, nil
}

// prune deletes records that finished more than a day ago.
func (s *jobStore) prune(records []jobRecord, now uint64) ([]jobRecord, error) {
	var kept []jobRecord
	for _, record := range records {
		if !record.expired(now) {
			kept = append(kept, record)
		} else if err := s.remove(record.ID); err != nil {
			return nil, err
		}
	}
	return kept, nil
}

// makeRoom evicts the oldest announced records of an over-full store.
func (s *jobStore) makeRoom(records []jobRecord) ([]jobRecord, error) {
	for len(records) > maxJobRecords {
		victim := -1
		for index := range records {
			record := &records[index]
			if record.reclaimable() && (victim < 0 || record.FinishedAt < records[victim].FinishedAt ||
				record.FinishedAt == records[victim].FinishedAt && record.Sequence < records[victim].Sequence) {
				victim = index
			}
		}
		if victim < 0 {
			return nil, errors.New("job count exceeds 128")
		}
		if err := s.remove(records[victim].ID); err != nil {
			return nil, err
		}
		records = slices.Delete(records, victim, victim+1)
	}
	return records, nil
}
