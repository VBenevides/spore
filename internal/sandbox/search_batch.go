// The walk is sequential. Files are read and matched in batches on several
// processors, and every effect is applied in walk order, so the result does not
// depend on which file finishes first.

package sandbox

import (
	"runtime"
	"sync"
	"sync/atomic"
)

const (
	searchWorkers = 8
	// The first file is searched alone, so an early result limit costs little.
	// The batches then double up to searchBatch.
	searchBatch = 256
	// A larger file is searched alone, so memory holds one of them at a time.
	searchSharedBytes = 4 << 20
)

// fileResult is what one file gives.
type fileResult struct {
	skipped skipKind
	matches []searchMatch
	err     error
}

type skipKind uint8

const (
	searched skipKind = iota
	skippedOther
	skippedDenied
	skippedUnreadable
	skippedBinary
	skippedSymlink
)

// step is a file to search, or a file that the walk already skipped.
type step struct {
	path, relative string
	result         fileResult
}

func (s *search) count(skipped skipKind) {
	s.results.SkippedFiles++
	switch skipped {
	case skippedDenied:
		s.results.SkippedDenied++
	case skippedUnreadable:
		s.results.SkippedUnreadable++
	case skippedBinary:
		s.results.SkippedBinary++
	case skippedSymlink:
		s.results.SkippedSymlinks++
	}
}

// skip counts an entry after the files that come before it.
func (s *search) skip(skipped skipKind) {
	if len(s.queue) == 0 {
		s.count(skipped)
		return
	}
	s.queue = append(s.queue, step{result: fileResult{skipped: skipped}})
}

// add queues a file, and searches the batch when it is full.
func (s *search) add(path, relative string, size int64) error {
	large := size > searchSharedBytes
	if large {
		if err := s.flush(); err != nil || s.done {
			return err
		}
	}
	s.queue = append(s.queue, step{path: path, relative: relative})
	s.queued++
	if large || s.queued >= max(s.batch, 1) {
		return s.flush()
	}
	return nil
}

// flush searches the queued files and applies the results in order.
func (s *search) flush() error {
	queue := s.queue
	s.queue, s.queued = s.queue[:0], 0
	if len(queue) == 0 || s.done {
		return nil
	}
	s.batch = min(max(s.batch*2, searchWorkers), searchBatch)
	var next atomic.Int64
	work := func() {
		for i := int(next.Add(1)) - 1; i < len(queue); i = int(next.Add(1)) - 1 {
			if queue[i].path != "" {
				queue[i].result = s.searchFile(queue[i].path, queue[i].relative)
			}
		}
	}
	var group sync.WaitGroup
	for range min(searchWorkers, runtime.GOMAXPROCS(0), len(queue)) - 1 {
		group.Go(work)
	}
	work()
	group.Wait()
	for _, step := range queue {
		result := step.result
		if result.err != nil {
			return result.err
		}
		if result.skipped != searched {
			s.count(result.skipped)
		}
		for _, match := range result.matches {
			if err := s.push(match); err != nil || s.done {
				return err
			}
		}
		if s.done {
			return nil
		}
	}
	return nil
}

// end stops the walk with reason, unless an earlier file ended it.
func (s *search) end(reason string) error {
	if err := s.flush(); err != nil || s.done {
		return err
	}
	s.stop(reason)
	return nil
}

// fail returns err, unless an earlier file ended the search.
func (s *search) fail(err error) error {
	if earlier := s.flush(); earlier != nil || s.done {
		return earlier
	}
	return err
}
