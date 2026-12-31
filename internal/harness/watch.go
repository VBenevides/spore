package harness

import "sync"

// Subscription receives coalesced snapshots. Close releases it without a
// background goroutine. Each snapshot belongs to that subscriber.
type Subscription[T any] struct {
	Values <-chan T
	close  func()
}

func (s *Subscription[T]) Close() {
	if s != nil && s.close != nil {
		s.close()
	}
}

type latestWatch[T any] struct {
	mu          sync.Mutex
	current     T
	clone       func(T) T
	next        uint64
	subscribers map[uint64]chan T
	closed      bool
}

func newLatestWatch[T any](value T, clone func(T) T) *latestWatch[T] {
	return &latestWatch[T]{current: clone(value), clone: clone, subscribers: map[uint64]chan T{}}
}
func (w *latestWatch[T]) subscribe() *Subscription[T] {
	w.mu.Lock()
	defer w.mu.Unlock()
	values := make(chan T, 1)
	if w.closed {
		close(values)
		return &Subscription[T]{Values: values}
	}
	id := w.next
	w.next++
	values <- w.clone(w.current)
	w.subscribers[id] = values
	return &Subscription[T]{Values: values, close: func() {
		w.mu.Lock()
		defer w.mu.Unlock()
		if channel, ok := w.subscribers[id]; ok {
			delete(w.subscribers, id)
			close(channel)
		}
	}}
}
func (w *latestWatch[T]) publish(value T) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.closed {
		return
	}
	w.current = w.clone(value)
	for _, channel := range w.subscribers {
		select {
		case <-channel:
		default:
		}
		channel <- w.clone(value)
	}
}
func (w *latestWatch[T]) closeAll() {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.closed {
		return
	}
	w.closed = true
	for id, channel := range w.subscribers {
		close(channel)
		delete(w.subscribers, id)
	}
}
