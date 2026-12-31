package server

// Metadata-only completion logs, including streamed response lifetimes.

import (
	"io"
	"sync"
	"time"
)

type failureSlot struct {
	mu    sync.Mutex
	value *string
}

func newFailureSlot() *failureSlot { return &failureSlot{} }

func (f *failureSlot) set(message string) {
	if f == nil {
		return
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	copy := message
	f.value = &copy
}

func (f *failureSlot) get() *string {
	if f == nil {
		return nil
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.value == nil {
		return nil
	}
	copy := *f.value
	return &copy
}

type proxyLogging struct {
	reports *Reports
	model   string
}

type telemetryRecord struct {
	reports  *Reports
	id       uint64
	started  time.Time
	status   uint16
	failure  *failureSlot
	complete bool
	finished bool
	mu       sync.Mutex
}

func telemetryRecordFor(method, path string, logging *proxyLogging) *telemetryRecord {
	if logging == nil || logging.reports == nil {
		return nil
	}
	category := "OTHER"
	switch method {
	case "GET", "POST":
		category = method
	}
	id := logging.reports.Begin(category, telemetryPath(path), logging.model)
	return &telemetryRecord{
		reports: logging.reports, id: id, started: time.Now(), status: 499,
		failure: newFailureSlot(),
	}
}

func telemetryPath(path string) string {
	switch path {
	case "/v1/models", "/v1/chat/completions", "/v1/responses", "/v1/messages", "/v1/messages/count_tokens":
		return path
	}
	return "<unknown endpoint>"
}

func (r *telemetryRecord) finish(complete bool) {
	if r == nil {
		return
	}
	r.mu.Lock()
	if r.finished {
		r.mu.Unlock()
		return
	}
	r.finished = true
	r.complete = complete
	status := r.status
	failure := r.failure
	started := r.started
	id := r.id
	reports := r.reports
	r.mu.Unlock()
	var message *string
	if failure != nil {
		message = failure.get()
	}
	if message == nil && !complete {
		interrupted := "Response interrupted before completion"
		message = &interrupted
	}
	reports.Finish(id, status, started, message)
}

func telemetryRecordForget(r *telemetryRecord) {
	// Dropping an unconsumed response records it as interrupted at status 499.
	r.finish(false)
}

func telemetryWrap(response *Response, record *telemetryRecord) *Response {
	if record == nil {
		return response
	}
	record.mu.Lock()
	record.status = uint16(response.status)
	record.mu.Unlock()
	if response.failure != nil {
		record.failure = response.failure
	} else if response.status < 200 || response.status >= 300 {
		record.failure.set("HTTP request rejected")
	}
	response.body = &recordBody{body: response.body, record: record}
	return response
}

type recordBody struct {
	body   io.ReadCloser
	record *telemetryRecord
	once   sync.Once
}

func (b *recordBody) Read(target []byte) (int, error) {
	n, err := b.body.Read(target)
	if err != nil {
		b.once.Do(func() { b.record.finish(err == io.EOF) })
	}
	return n, err
}

func (b *recordBody) Close() error {
	err := b.body.Close()
	b.once.Do(func() { b.record.finish(false) })
	return err
}
