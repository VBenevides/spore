package harness

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"golang.org/x/sys/unix"

	"github.com/VBenevides/spore/internal/sandbox"
)

// AbandonedScratchHours is how long unowned scratch stays before cleanup.
const AbandonedScratchHours uint64 = 12

// LiveScratchNoticeBytes is the report threshold for live scratch.
const LiveScratchNoticeBytes uint64 = 1024 * 1024 * 1024

// StoragePolicy bounds one cleanup pass.
type StoragePolicy struct {
	SessionHours      uint64
	ArchivedToolBytes uint64
}

// PolicyFromConfig reads cleanup bounds from configuration.
func PolicyFromConfig(config *Config) StoragePolicy {
	return StoragePolicy{
		SessionHours:      saturatingMul(config.SessionRetentionDays, 24),
		ArchivedToolBytes: saturatingMul(config.ArchivedToolLimitKB, 1024),
	}
}

func saturatingMul(a, b uint64) uint64 {
	if a == 0 || b == 0 {
		return 0
	}
	if a > math.MaxUint64/b {
		return math.MaxUint64
	}
	return a * b
}

// StorageReport is what one cleanup pass changed.
type StorageReport struct {
	SessionsDeleted          int    `json:"sessions_deleted"`
	LiveSkipped              int    `json:"live_skipped"`
	ShellEntriesDeleted      int    `json:"shell_entries_deleted"`
	ProjectTmpEntriesDeleted int    `json:"project_tmp_entries_deleted"`
	ToolsPruned              int    `json:"tools_pruned"`
	BytesFreed               uint64 `json:"bytes_freed"`
	Errors                   int    `json:"errors"`
	ScratchAbandoned         int    `json:"scratch_abandoned"`
	LiveScratchBytes         uint64 `json:"live_scratch_bytes"`
}

// Report is the storage report name used by cleanup callers.
type Report = StorageReport

// ReportJSON writes the report as JSON.
func (r *StorageReport) JSON() jsontext.Value { return mustJSON(r) }

// Changed reports whether the pass removed anything.
func (r *StorageReport) Changed() bool {
	return r.SessionsDeleted > 0 || r.ShellEntriesDeleted > 0 || r.ToolsPruned > 0 ||
		r.BytesFreed > 0 || r.ScratchAbandoned > 0 || r.ProjectTmpEntriesDeleted > 0
}

// Clean removes idle sessions and scratch, then prunes archived tools.
func Clean(stateDir string, policy StoragePolicy, keepSession *string) StorageReport {
	var report StorageReport
	now := time.Now()
	purgeTrash(stateDir, keepSession, now, &report)
	abandonedAfter := time.Duration(AbandonedScratchHours) * time.Hour
	deleteAbandonedScratch(stateDir, keepSession, now, abandonedAfter, &report)
	deleteAbandonedSessionTmp(stateDir, sandbox.HostTmp(), keepSession, now, abandonedAfter, &report)
	if policy.SessionHours > 0 {
		seconds := saturatingMul(policy.SessionHours, 3600)
		if seconds > uint64(math.MaxInt64/int64(time.Second)) {
			return report
		}
		retention := time.Duration(seconds) * time.Second
		if now.Add(-retention).After(now) {
			return report
		}
		cutoff := now.Add(-retention)
		deleteIdleSessions(stateDir, cutoff, keepSession, &report)
		deleteShellScratch(stateDir, cutoff, &report)
	}
	limit := math.MaxInt
	if policy.ArchivedToolBytes < uint64(math.MaxInt) {
		limit = int(policy.ArchivedToolBytes)
	}
	pruneArchivedTools(stateDir, limit, keepSession, &report)
	return report
}

// CleanProjectTmp removes old files inside workspace/.agent-work/tmp.
func CleanProjectTmp(workspace string, report *StorageReport) {
	cleanProjectTmpAt(workspace, time.Now(), report)
}

// CleanupInterval is how often the server repeats cleanup while it runs.
const CleanupInterval = 30 * 60 * time.Second

// RunPeriodicCleanup repeats the cleanup until stop closes. Each pass runs in
// its own goroutine and a slow pass is never started twice. current names the
// session this process owns at each tick.
func RunPeriodicCleanup(ctx context.Context, stateDir, workspace string, policy StoragePolicy, current func() string, interval time.Duration, stop <-chan struct{}, report func(*StorageReport)) {
	if interval <= 0 {
		interval = CleanupInterval
	}
	ticker := time.NewTicker(interval)
	defer ticker.Stop()
	var running chan struct{}
	for {
		select {
		case <-ctx.Done():
			if running != nil {
				<-running
			}
			return
		case <-stop:
			if running != nil {
				<-running
			}
			return
		case <-ticker.C:
		}
		if running != nil {
			select {
			case <-running:
			default:
				continue
			}
		}
		done := make(chan struct{})
		running = done
		session := ""
		if current != nil {
			session = current()
		}
		go func(session string, done chan struct{}) {
			defer close(done)
			var keep *string
			if session != "" {
				keep = &session
			}
			result := Clean(stateDir, policy, keep)
			CleanProjectTmp(workspace, &result)
			if report != nil && (result.Changed() || LiveScratchNotice(&result) != nil) {
				copied := result
				report(&copied)
			}
		}(session, done)
	}
}

func openDirectory(path string) (*os.File, error) {
	fd, err := unix.Open(path, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	return os.NewFile(uintptr(fd), path), nil
}

func descriptorPath(file *os.File) string {
	return fmt.Sprintf("/proc/self/fd/%d", file.Fd())
}

func recordStorageError(err error, report *StorageReport) {
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		report.Errors++
	}
}

func openProjectTmp(workspace string, report *StorageReport) *os.File {
	directory, err := openDirectory(workspace)
	if err != nil {
		recordStorageError(err, report)
		return nil
	}
	for _, name := range []string{".agent-work", "tmp"} {
		path := descriptorPath(directory) + "/" + name
		meta, err := os.Lstat(path)
		if err != nil {
			recordStorageError(err, report)
			recordStorageError(directory.Close(), report)
			return nil
		}
		if !meta.IsDir() {
			recordStorageError(directory.Close(), report)
			return nil
		}
		child, err := openDirectory(path)
		if err != nil {
			recordStorageError(err, report)
			recordStorageError(directory.Close(), report)
			return nil
		}
		if err := directory.Close(); err != nil {
			recordStorageError(err, report)
			recordStorageError(child.Close(), report)
			return nil
		}
		directory = child
	}
	return directory
}

type tmpFrame struct {
	file    *os.File
	entries []os.DirEntry
	next    int
}

func cleanProjectTmpAt(workspace string, now time.Time, report *StorageReport) {
	root := openProjectTmp(workspace, report)
	if root == nil {
		return
	}
	defer func() { recordStorageError(root.Close(), report) }()
	entries, err := os.ReadDir(descriptorPath(root))
	if err != nil {
		recordStorageError(err, report)
		return
	}
	maxAge := time.Duration(AbandonedScratchHours) * time.Hour
	pending := []tmpFrame{{file: root, entries: entries}}
	for len(pending) > 0 {
		frame := &pending[len(pending)-1]
		if frame.next >= len(frame.entries) {
			if frame.file != root {
				recordStorageError(frame.file.Close(), report)
			}
			pending = pending[:len(pending)-1]
			continue
		}
		child := frame.entries[frame.next]
		frame.next++
		path := descriptorPath(frame.file) + "/" + child.Name()
		meta, err := os.Lstat(path)
		if err != nil {
			recordStorageError(err, report)
			continue
		}
		if meta.IsDir() {
			opened, err := openDirectory(path)
			if err != nil {
				recordStorageError(err, report)
				continue
			}
			childEntries, err := os.ReadDir(descriptorPath(opened))
			if err != nil {
				recordStorageError(opened.Close(), report)
				recordStorageError(err, report)
				continue
			}
			pending = append(pending, tmpFrame{file: opened, entries: childEntries})
			continue
		}
		if !olderThan(meta, now, maxAge) {
			continue
		}
		if err := os.Remove(path); err != nil {
			recordStorageError(err, report)
		} else {
			report.ProjectTmpEntriesDeleted++
			if meta.Mode().IsRegular() {
				report.BytesFreed = saturatingAdd(report.BytesFreed, uint64(meta.Size()))
			}
		}
	}
}

func olderThan(meta os.FileInfo, now time.Time, maxAge time.Duration) bool {
	modified := meta.ModTime()
	if modified.IsZero() || modified.After(now) {
		return false
	}
	return now.Sub(modified) >= maxAge
}

func deleteIfAbandoned(path string, kept bool, now time.Time, maxAge time.Duration, report *StorageReport) {
	meta, err := os.Lstat(path)
	if err != nil {
		return
	}
	if meta.Mode()&os.ModeSymlink != 0 {
		_ = os.Remove(path)
		return
	}
	if !meta.IsDir() {
		return
	}
	owner := sandbox.ScratchOwnerState(path)
	if owner == sandbox.OwnerLive || kept {
		report.LiveScratchBytes = saturatingAdd(report.LiveScratchBytes, directoryBytes(path))
		return
	}
	if owner == sandbox.OwnerUnknown && !olderThan(meta, now, maxAge) {
		return
	}
	sandbox.RemoveOutputTree(path)
	if _, err := os.Lstat(path); err == nil {
		report.Errors++
	} else {
		report.ScratchAbandoned++
	}
}

func deleteAbandonedScratch(stateDir string, keepSession *string, now time.Time, maxAge time.Duration, report *StorageReport) {
	shell := ShellDir(stateDir)
	entries, err := os.ReadDir(shell)
	if err != nil {
		return
	}
	for _, session := range entries {
		name := session.Name()
		if !isSessionScratch(name) {
			continue
		}
		root := filepath.Join(shell, name)
		rootMeta, err := os.Lstat(root)
		if err != nil || !rootMeta.IsDir() {
			continue
		}
		ownedHere := keepSession != nil && *keepSession == name
		children, err := os.ReadDir(root)
		if err != nil {
			continue
		}
		for _, child := range children {
			childName := child.Name()
			if !strings.HasPrefix(childName, "spore-sandbox-output-") {
				continue
			}
			deleteIfAbandoned(filepath.Join(root, childName), ownedHere, now, maxAge, report)
		}
	}
}

func deleteAbandonedSessionTmp(stateDir, hostTmp string, keepSession *string, now time.Time, maxAge time.Duration, report *StorageReport) {
	places := []string{
		filepath.Join(hostTmp, "spore"),
		filepath.Join(ShellDir(stateDir), "tmp"),
	}
	for _, place := range places {
		meta, err := os.Lstat(place)
		if err != nil || !meta.IsDir() {
			continue
		}
		children, err := os.ReadDir(place)
		if err != nil {
			continue
		}
		for _, child := range children {
			name := child.Name()
			id, ok := strings.CutPrefix(name, sandbox.PrivateTmpPrefix)
			if !ok {
				continue
			}
			deleteIfAbandoned(filepath.Join(place, name), keepSession != nil && *keepSession == id, now, maxAge, report)
		}
	}
}

func deleteIdleSessions(stateDir string, cutoff time.Time, keepSession *string, report *StorageReport) {
	for _, candidate := range sessionCandidates(stateDir) {
		if keepSession != nil && candidate.ID == *keepSession {
			continue
		}
		if !candidate.Modified.Before(cutoff) {
			continue
		}
		journal, err := OpenIdleJournal(candidate.Path)
		if err != nil {
			report.Errors++
			continue
		}
		if journal == nil {
			report.LiveSkipped++
			continue
		}
		size := uint64(0)
		if info, err := os.Stat(candidate.Path); err == nil {
			size = uint64(info.Size())
		}
		if err := journal.Delete(); err != nil {
			report.Errors++
			continue
		}
		report.SessionsDeleted++
		report.BytesFreed = saturatingAdd(report.BytesFreed, size)
		for _, owned := range []string{
			filepath.Join(SessionsDir(stateDir), candidate.ID),
			filepath.Join(stateDir, "jobs", candidate.ID),
			filepath.Join(ShellDir(stateDir), candidate.ID),
		} {
			bytes, err := removeOwned(owned)
			if err != nil {
				report.Errors++
			} else {
				report.BytesFreed = saturatingAdd(report.BytesFreed, bytes)
			}
		}
	}
}

func deleteShellScratch(stateDir string, cutoff time.Time, report *StorageReport) {
	shell := ShellDir(stateDir)
	entries, err := os.ReadDir(shell)
	if err != nil {
		return
	}
	for _, entry := range entries {
		name := entry.Name()
		scratch := strings.HasPrefix(name, "spore-")
		if isSessionScratch(name) {
			path := SessionPath(stateDir, name)
			if info, err := os.Stat(path); err != nil || !info.Mode().IsRegular() {
				scratch = true
			}
		}
		if !scratch {
			continue
		}
		metadata, err := entry.Info()
		if err != nil {
			continue
		}
		modified := metadata.ModTime()
		if modified.IsZero() {
			modified = time.Unix(0, 0)
		}
		if !modified.Before(cutoff) {
			continue
		}
		path := filepath.Join(shell, name)
		if info, err := os.Lstat(path); err == nil && info.Mode()&os.ModeSymlink != 0 {
			_ = os.Remove(path)
			continue
		}
		bytes, err := removeOwned(path)
		if err != nil {
			report.Errors++
		} else {
			report.ShellEntriesDeleted++
			report.BytesFreed = saturatingAdd(report.BytesFreed, bytes)
		}
	}
}

func isSessionScratch(name string) bool {
	if len(name) != 8 {
		return false
	}
	for i := 0; i < len(name); i++ {
		b := name[i]
		if !isASCIIAlnum(b) {
			return false
		}
	}
	return true
}

const (
	cleanupStampFile  = "cleanup-stamps.json"
	cleanupStampLimit = 4 * 1024 * 1024
)

type fileStamp struct {
	Len           uint64 `json:"len"`
	Modified      uint64 `json:"modified"`
	ModifiedNanos uint32 `json:"modified_nanos"`
	Changed       uint64 `json:"changed"`
	ChangedNanos  uint32 `json:"changed_nanos"`
	Inode         uint64 `json:"inode"`
}

type cleanedSession struct {
	File              fileStamp `json:"file"`
	ArchivedToolBytes uint64    `json:"archived_tool_bytes"`
}

type cleanupStamps struct {
	Sessions map[string]cleanedSession `json:"sessions"`
}

func stampOf(path string) *fileStamp {
	meta, err := os.Lstat(path)
	if err != nil || !meta.Mode().IsRegular() {
		return nil
	}
	modified := meta.ModTime()
	if modified.Before(time.Unix(0, 0)) {
		return nil
	}
	stamp := &fileStamp{
		Len:           uint64(meta.Size()),
		Modified:      uint64(modified.Unix()),
		ModifiedNanos: uint32(modified.Nanosecond()),
	}
	if info, ok := meta.Sys().(*syscall.Stat_t); ok {
		stamp.Changed = uint64(info.Ctim.Sec)
		stamp.ChangedNanos = uint32(info.Ctim.Nsec)
		stamp.Inode = uint64(info.Ino)
	}
	return stamp
}

func loadCleanupStamps(stateDir string) cleanupStamps {
	path := filepath.Join(stateDir, cleanupStampFile)
	meta, err := os.Lstat(path)
	if err != nil || !meta.Mode().IsRegular() || meta.Size() > cleanupStampLimit {
		return cleanupStamps{Sessions: map[string]cleanedSession{}}
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return cleanupStamps{Sessions: map[string]cleanedSession{}}
	}
	var stamps cleanupStamps
	if json.Unmarshal(data, &stamps) != nil || stamps.Sessions == nil {
		return cleanupStamps{Sessions: map[string]cleanedSession{}}
	}
	return stamps
}

func saveCleanupStamps(stateDir string, stamps *cleanupStamps) error {
	path := filepath.Join(stateDir, cleanupStampFile)
	file, err := os.CreateTemp(stateDir, ".tmp")
	if err != nil {
		return rustIOError(err)
	}
	temporary := file.Name()
	data, err := json.Marshal(stamps, json.Deterministic(true))
	if err != nil {
		return discardReplacement(temporary, file, err)
	}
	if _, err := file.Write(data); err != nil {
		return discardReplacement(temporary, file, rustIOError(err))
	}
	if err := file.Close(); err != nil {
		_ = os.Remove(temporary)
		return rustIOError(err)
	}
	if err := os.Rename(temporary, path); err != nil {
		_ = os.Remove(temporary)
		return rustIOError(err)
	}
	return nil
}

func pruneCandidate(candidate SessionCandidate, current *fileStamp, limit uint64, stamps *cleanupStamps, report *StorageReport) bool {
	journal, err := OpenIdleJournal(candidate.Path)
	if err != nil {
		report.Errors++
		_, existed := stamps.Sessions[candidate.ID]
		delete(stamps.Sessions, candidate.ID)
		return existed
	}
	if journal == nil {
		_, existed := stamps.Sessions[candidate.ID]
		delete(stamps.Sessions, candidate.ID)
		return existed
	}
	pruned, saved, pruneErr := journal.PruneArchivedTools(int(limit))
	if pruneErr = closeAfter(journal.file, pruneErr); pruneErr != nil {
		report.Errors++
		_, existed := stamps.Sessions[candidate.ID]
		delete(stamps.Sessions, candidate.ID)
		return existed
	}
	report.ToolsPruned += pruned
	report.BytesFreed = saturatingAdd(report.BytesFreed, saved)
	stamp := stampOf(candidate.Path)
	if stamp == nil {
		stamp = current
	}
	if stamp == nil {
		return false
	}
	stamps.Sessions[candidate.ID] = cleanedSession{File: *stamp, ArchivedToolBytes: limit}
	return true
}

func pruneArchivedTools(stateDir string, limit int, keepSession *string, report *StorageReport) {
	stamps := loadCleanupStamps(stateDir)
	dirty := false
	limitValue := uint64(limit)
	seen := map[string]bool{}
	for _, candidate := range sessionCandidates(stateDir) {
		seen[candidate.ID] = true
		if keepSession != nil && candidate.ID == *keepSession {
			continue
		}
		current := stampOf(candidate.Path)
		if current != nil {
			if saved, ok := stamps.Sessions[candidate.ID]; ok && saved.File == *current && saved.ArchivedToolBytes == limitValue {
				continue
			}
		}
		if pruneCandidate(candidate, current, uint64(limit), &stamps, report) {
			dirty = true
		}
	}
	if len(stamps.Sessions) != len(seen) {
		dirty = true
	}
	for id := range stamps.Sessions {
		if !seen[id] {
			delete(stamps.Sessions, id)
		}
	}
	if dirty {
		_ = saveCleanupStamps(stateDir, &stamps)
	}
}

func removeOwned(path string) (uint64, error) {
	meta, err := os.Lstat(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return 0, nil
		}
		return 0, rustIOError(err)
	}
	if meta.Mode()&os.ModeSymlink != 0 {
		if err := os.Remove(path); err != nil {
			return 0, rustIOError(err)
		}
		return 0, nil
	}
	if meta.Mode().IsRegular() {
		size := uint64(meta.Size())
		if err := os.Remove(path); err != nil {
			return 0, rustIOError(err)
		}
		return size, nil
	}
	if !meta.IsDir() {
		return 0, nil
	}
	size := directoryBytes(path)
	if err := os.RemoveAll(path); err != nil {
		return 0, rustIOError(err)
	}
	return size, nil
}

func directoryBytes(root string) uint64 {
	const limit = 4096
	total := uint64(0)
	pending := []string{root}
	seen := 0
	for len(pending) > 0 {
		directory := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		entries, err := os.ReadDir(directory)
		if err != nil {
			continue
		}
		for _, entry := range entries {
			seen++
			if seen > limit {
				return total
			}
			info, err := entry.Info()
			if err != nil {
				continue
			}
			if info.IsDir() {
				pending = append(pending, filepath.Join(directory, entry.Name()))
			} else {
				total = saturatingAdd(total, uint64(info.Size()))
			}
		}
	}
	return total
}

// StorageSummary is the one-line cleanup result for the client.
func StorageSummary(report *StorageReport) string {
	if !report.Changed() {
		return "Storage clean: nothing to remove."
	}
	var parts []string
	if report.SessionsDeleted > 0 {
		parts = append(parts, fmt.Sprintf("%d session(s)", report.SessionsDeleted))
	}
	if report.ShellEntriesDeleted > 0 {
		parts = append(parts, fmt.Sprintf("%d scratch dir(s)", report.ShellEntriesDeleted))
	}
	if report.ToolsPruned > 0 {
		parts = append(parts, fmt.Sprintf("%d archived tool output(s)", report.ToolsPruned))
	}
	if report.ScratchAbandoned > 0 {
		parts = append(parts, fmt.Sprintf("%d abandoned sandbox dir(s)", report.ScratchAbandoned))
	}
	if report.ProjectTmpEntriesDeleted > 0 {
		parts = append(parts, fmt.Sprintf("%d project temporary file(s)", report.ProjectTmpEntriesDeleted))
	}
	line := fmt.Sprintf("Storage clean: %s freed with %s.", humanSize(report.BytesFreed), strings.Join(parts, ", "))
	if report.LiveSkipped > 0 {
		line += fmt.Sprintf(" Kept %d live session(s).", report.LiveSkipped)
	}
	if report.Errors > 0 {
		line += fmt.Sprintf(" %d path(s) failed.", report.Errors)
	}
	return line
}

// LiveScratchNotice reports large data that live sessions retain.
func LiveScratchNotice(report *StorageReport) *string {
	if report.LiveScratchBytes < LiveScratchNoticeBytes {
		return nil
	}
	line := fmt.Sprintf("Live sandbox data uses %s. It stays until its session ends.", humanSize(report.LiveScratchBytes))
	return &line
}

func humanSize(value uint64) string {
	units := []string{"B", "KiB", "MiB", "GiB", "TiB"}
	size := float64(value)
	unit := 0
	for size >= 1024.0 && unit+1 < len(units) {
		size /= 1024.0
		unit++
	}
	if unit == 0 {
		return fmt.Sprintf("%d B", value)
	}
	return fmt.Sprintf("%.1f %s", size, units[unit])
}
