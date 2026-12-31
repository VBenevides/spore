package tui

import (
	"errors"
	"io"
	"slices"
	"sync"
	"time"
)

// DraftSnapshot rebuilds expanded composer text only when the editor revision
// changes. Caret movement does not invalidate it.
type DraftSnapshot struct {
	revision    uint64
	hasRevision bool
	text, saved string
}

func (s *DraftSnapshot) Text(editor *Editor) string {
	if !s.hasRevision || s.revision != editor.Revision() {
		s.text = editor.ExpandedText()
		s.revision = editor.Revision()
		s.hasRevision = true
	}
	return s.text
}
func (s *DraftSnapshot) Saved() string { return s.saved }
func (s *DraftSnapshot) MarkSaved()    { s.saved = s.text }
func (s *DraftSnapshot) Reset()        { s.saved = ""; s.hasRevision = false }

type draftQueue struct {
	pending             *draftRequest
	completed           uint64
	failed, unreadError bool
	closing             bool
}
type draftRequest struct {
	revision uint64
	snapshot Persistence
}

// DraftWriter coalesces draft snapshots onto one background writer. Only exit
// paths wait for the disk, and a failed write closes persistence.
type DraftWriter struct {
	mu       sync.Mutex
	cond     *sync.Cond
	memory   Persistence
	queue    draftQueue
	revision uint64
	writer   func(*Persistence) error
}

func NewDraftWriter(memory Persistence) (*DraftWriter, error) {
	return newDraftWriterWith(memory, func(snapshot *Persistence) error { return snapshot.Save() })
}

func newDraftWriterWith(memory Persistence, write func(*Persistence) error) (*DraftWriter, error) {
	w := &DraftWriter{memory: memory, writer: write}
	w.cond = sync.NewCond(&w.mu)
	go w.loop()
	return w, nil
}

func (w *DraftWriter) loop() {
	for {
		w.mu.Lock()
		for w.queue.pending == nil && !w.queue.closing {
			w.cond.Wait()
		}
		request := w.queue.pending
		if request == nil {
			w.mu.Unlock()
			return
		}
		w.queue.pending = nil
		failed := w.queue.failed
		w.mu.Unlock()
		var e error
		if failed {
			e = errors.New("draft persistence is closed")
		} else {
			e = w.writer(&request.snapshot)
		}
		w.mu.Lock()
		if e != nil && !w.queue.failed {
			w.queue.failed = true
			w.queue.unreadError = true
		}
		w.queue.completed = request.revision
		w.cond.Broadcast()
		w.mu.Unlock()
	}
}

func (w *DraftWriter) History() []string { return w.memory.History() }

func (w *DraftWriter) SelectSession(session string) []string {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.memory.SetSession(session) {
		return w.memory.History()
	}
	return nil
}
func (w *DraftWriter) SetWorkspace(workspace string) string {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.memory.SetWorkspace(workspace)
}
func (w *DraftWriter) MemoryDraft() string { return w.memory.Draft() }
func (w *DraftWriter) Remember(text string) {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.memory.Remember(text)
}
func (w *DraftWriter) SaveDraft(text string) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.memory.SetDraft(text)
	if w.queue.failed {
		return errors.New("composer draft could not be saved")
	}
	w.revision++
	w.queue.pending = &draftRequest{revision: w.revision, snapshot: clonePersistence(w.memory)}
	w.cond.Signal()
	return nil
}
func (w *DraftWriter) ClearDraft() error { return w.SaveDraft("") }
func (w *DraftWriter) TakeError() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	unread := w.queue.unreadError
	w.queue.unreadError = false
	return unread
}
func (w *DraftWriter) Deadline(now time.Time) *time.Time {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.queue.completed < w.revision || w.queue.unreadError {
		deadline := now.Add(10 * time.Millisecond)
		return &deadline
	}
	return nil
}
func (w *DraftWriter) Flush(timeout time.Duration) error {
	deadline := time.Now().Add(timeout)
	for {
		w.mu.Lock()
		if w.queue.failed {
			w.mu.Unlock()
			return errors.New("composer draft could not be saved")
		}
		if w.queue.completed >= w.revision {
			w.mu.Unlock()
			return nil
		}
		w.mu.Unlock()
		if !time.Now().Before(deadline) {
			return errors.New("composer draft save timed out")
		}
		time.Sleep(time.Millisecond)
	}
}
func (w *DraftWriter) Close() {
	w.mu.Lock()
	w.queue.closing = true
	w.cond.Broadcast()
	w.mu.Unlock()
}

// DraftDebounce limits how often a changed draft is saved: 200 ms after the
// newest edit, and at most 2 s after the first unsaved edit.
type DraftDebounce struct {
	last       string
	firstDirty *time.Time
	changed    *time.Time
}

func (d *DraftDebounce) Deadline(text, saved string, now time.Time) *time.Time {
	if text == saved {
		d.firstDirty = nil
		d.changed = nil
		d.last = ""
		return nil
	}
	if d.firstDirty == nil {
		first := now
		d.firstDirty = &first
	}
	if d.changed == nil || d.last != text {
		d.last = text
		changed := now
		d.changed = &changed
	}
	quiet := d.changed.Add(200 * time.Millisecond)
	oldest := d.firstDirty.Add(2 * time.Second)
	deadline := quiet
	if oldest.Before(deadline) {
		deadline = oldest
	}
	return &deadline
}
func (d *DraftDebounce) Reset() { *d = DraftDebounce{} }

func clonePersistence(source Persistence) Persistence {
	clone := source
	clone.histories = map[string][]string{}
	for session, entries := range source.histories {
		clone.histories[session] = slices.Clone(entries)
	}
	clone.drafts = map[string]string{}
	for key, value := range source.drafts {
		clone.drafts[key] = value
	}
	return clone
}

var _ = io.EOF
