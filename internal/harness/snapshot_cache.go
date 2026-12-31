package harness

import (
	"sync"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

type snapshotMetadataCache struct {
	mu                sync.Mutex
	historyFirst      *models.Message
	historyCount      int
	historyGeneration uint64
	historyBytes      int
	valid             bool
}

// replaceHistoryLocked installs owned history while the application lock is held.
func (a *Application) replaceHistoryLocked(history []models.Message) {
	a.history = history
	a.historyGeneration++
	a.snapshotCache.mu.Lock()
	a.snapshotCache.historyFirst = nil
	a.snapshotCache.valid = false
	a.snapshotCache.mu.Unlock()
}

// historyByteCountLocked runs under the application read lock. Its own mutex
// serializes first use by concurrent Snapshot calls without a lock upgrade.
func (a *Application) historyByteCountLocked() int {
	cache := &a.snapshotCache
	cache.mu.Lock()
	defer cache.mu.Unlock()
	var first *models.Message
	if len(a.history) > 0 {
		first = &a.history[0]
	}
	if !cache.valid || cache.historyGeneration != a.historyGeneration || cache.historyCount != len(a.history) || cache.historyFirst != first {
		count, ok := encodedHistoryLen(a.history)
		if !ok {
			return 0
		}
		cache.historyFirst = first
		cache.historyCount = len(a.history)
		cache.historyGeneration = a.historyGeneration
		cache.historyBytes = count
		cache.valid = true
	}
	return cache.historyBytes
}

type sessionPageMetadata struct {
	valid   bool
	count   int
	archive *ArchiveReader
	pages   []protocol.Page
}

// pageSnapshot returns a private summary, not the cached page slice.
func (s *Session) pageSnapshot() (int, any) {
	writer := s.shared
	writer.mu.Lock()
	defer writer.mu.Unlock()
	s.mergeExternalLocked(writer)
	s.viewMu.Lock()
	defer s.viewMu.Unlock()
	cache := &s.cache.pages
	if !cache.valid || cache.count != len(s.records) || cache.archive != s.archive {
		cache.pages = IndexPagesWithArchive(s.records, s.archive)
		cache.count = len(s.records)
		cache.archive = s.archive
		cache.valid = true
	}
	if len(cache.pages) == 0 {
		return 0, nil
	}
	last := cache.pages[len(cache.pages)-1]
	if last.Archived != nil {
		archived := *last.Archived
		last.Archived = &archived
	}
	return len(cache.pages), last
}

// encodedHistoryLen is the length of the encoded history. It measures each
// message once, not the whole history after each turn.
func encodedHistoryLen(history []models.Message) (int, bool) {
	sizes := make([]int, len(history))
	// A resume measures every message here, before its first frame.
	forEachIndex(len(history), func(i int) {
		size, ok := history[i].EncodedLen()
		if !ok {
			size = -1
		}
		sizes[i] = size
	})
	total := 2 + max(len(history)-1, 0) // the brackets and commas
	for _, size := range sizes {
		if size < 0 {
			return 0, false
		}
		total += size
	}
	return total, true
}
