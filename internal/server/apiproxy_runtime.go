package server

// Private cross-process ownership and bounded shared proxy reports.

import (
	"crypto/rand"
	"encoding/binary"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/harness"
)

func proxyDirectory(state string) string {
	return filepath.Join(harness.AuthDir(state), "api-proxy")
}

func validateProxyStateFile(file *os.File) error {
	info, err := file.Stat()
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() || info.Mode().Perm()&0o077 != 0 {
		return errors.New("proxy state must be a private regular file")
	}
	return nil
}

func lockProxyFile(state string, create bool) (*os.File, error) {
	var none *os.File
	dir := proxyDirectory(state)
	authDirectory := harness.AuthDir(state)
	for _, path := range []string{state, authDirectory, dir} {
		info, err := os.Lstat(path)
		switch {
		case err == nil && info.Mode()&os.ModeSymlink != 0:
			return none, errors.New("proxy state directories must not be symlinks")
		case err == nil:
		case create && errors.Is(err, fs.ErrNotExist):
		default:
			return none, err
		}
		if err := harness.EnsurePrivateDir(path); err != nil {
			return none, err
		}
	}
	flags := os.O_RDONLY | os.O_WRONLY | syscall.O_NOFOLLOW | syscall.O_NONBLOCK
	if create {
		flags |= os.O_CREATE
	}
	file, err := os.OpenFile(filepath.Join(dir, "owner.lock"), flags, 0o600)
	if err != nil {
		return none, err
	}
	if err := validateProxyStateFile(file); err != nil {
		cleanup.Close(file)
		return none, err
	}
	return file, nil
}

// Lease owns the shared listener lock of one state directory.
type Lease struct {
	file *os.File
	once sync.Once
}

func AcquireLease(state string) (*Lease, error) {
	file, err := lockProxyFile(state, true)
	if err != nil {
		return nil, err
	}
	if err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		cleanup.Close(file)
		if errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EAGAIN) {
			return nil, errors.New("an API proxy is already running for this state directory")
		}
		return nil, err
	}
	return &Lease{file: file}, nil
}

func (l *Lease) release() {
	if l == nil {
		return
	}
	l.once.Do(func() {
		if l.file != nil {
			_ = syscall.Flock(int(l.file.Fd()), syscall.LOCK_UN)
			_ = l.file.Close()
		}
	})
}

// Running reports whether another process owns the shared proxy lock.
func proxyRunning(state string) (bool, error) {
	file, err := lockProxyFile(state, false)
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			return false, nil
		}
		return false, err
	}
	defer cleanup.Close(file)
	err = syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
	if err == nil {
		_ = syscall.Flock(int(file.Fd()), syscall.LOCK_UN)
		return false, nil
	}
	if errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EAGAIN) {
		return true, nil
	}
	return false, err
}

// ProxyReport reads the shared status document. It returns nil when no report
// exists and no listener is running.
func ProxyReport(state string) (jsontext.Value, bool, error) {
	live, err := proxyRunning(state)
	if err != nil {
		return nil, false, err
	}
	file, err := os.OpenFile(filepath.Join(proxyDirectory(state), "status.json"),
		os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		if !live && errors.Is(err, fs.ErrNotExist) {
			return nil, false, nil
		}
		return nil, false, err
	}
	defer cleanup.Close(file)
	if err := validateProxyStateFile(file); err != nil {
		return nil, false, err
	}
	data, err := io.ReadAll(io.LimitReader(file, 65537))
	if err != nil {
		return nil, false, err
	}
	if len(data) > 65536 {
		return nil, false, errors.New("proxy report exceeds the size limit")
	}
	object, ok := parseJSONObject(data)
	if !ok {
		return nil, false, errors.New("invalid proxy status")
	}
	if !live {
		object["enabled"] = jsontext.Value("false")
		object["active_configuration"] = jsontext.Value("null")
		if rawLogs, present := object["logs"]; present {
			if logs, ok := parseJSONArray(rawLogs); ok {
				for i, raw := range logs {
					log, ok := parseJSONObject(raw)
					if !ok {
						continue
					}
					status, present := log["status"]
					if !present || len(status) == 0 || status.Kind() == 'n' {
						log["status"] = jsontext.Value("499")
						log["error"] = mustJSONText("Proxy stopped before response completion")
						logs[i] = mustJSONText(log)
					}
				}
				object["logs"] = rawArray(logs)
			}
		}
	}
	return mustJSONText(object), true, nil
}

func rawArray(values []jsontext.Value) jsontext.Value {
	var out strings.Builder
	out.WriteByte('[')
	for i, value := range values {
		if i > 0 {
			out.WriteByte(',')
		}
		out.Write(value)
	}
	out.WriteByte(']')
	return jsontext.Value(out.String())
}

// Reports owns the coalesced status log writer.
type Reports struct {
	state   *reportsState
	pending *pendingReports
	writer  reportsWriter
	done    chan struct{}
	close   sync.Once
	dir     string
}

type reportsState struct {
	mu     sync.Mutex
	base   map[string]jsontext.Value
	logs   []jsontext.Value
	nextID uint64
}

type reportsWriter func(dir string, value jsontext.Value) error

type pendingState struct {
	value   jsontext.Value
	has     bool
	closed  bool
	queued  uint64
	written uint64
}

type pendingReports struct {
	mu    sync.Mutex
	cond  *sync.Cond
	state pendingState
}

func newPendingReports() *pendingReports {
	p := &pendingReports{}
	p.cond = sync.NewCond(&p.mu)
	return p
}

func (p *pendingReports) send(value jsontext.Value) uint64 {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.state.value = value
	p.state.has = true
	p.state.queued++
	sequence := p.state.queued
	p.cond.Broadcast()
	return sequence
}

func (p *pendingReports) close() {
	p.mu.Lock()
	p.state.closed = true
	p.cond.Broadcast()
	p.mu.Unlock()
}

func (p *pendingReports) next() (uint64, jsontext.Value, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	for {
		if p.state.has {
			value := p.state.value
			p.state.has = false
			return p.state.queued, value, true
		}
		if p.state.closed {
			return 0, nil, false
		}
		p.cond.Wait()
	}
}

func (p *pendingReports) written(sequence uint64) {
	p.mu.Lock()
	if sequence > p.state.written {
		p.state.written = sequence
	}
	p.cond.Broadcast()
	p.mu.Unlock()
}

func (p *pendingReports) wait(sequence uint64) {
	p.mu.Lock()
	for p.state.written < sequence {
		p.cond.Wait()
	}
	p.mu.Unlock()
}

func NewReports(state string, status map[string]any) (*Reports, error) {
	return newReportsWithWriter(state, status, writeProxyReport)
}

func newReportsWithWriter(state string, status map[string]any, writer reportsWriter) (*Reports, error) {
	raw := mustJSONText(status)
	object, ok := parseJSONObject(raw)
	if !ok {
		return nil, errors.New("invalid proxy report status")
	}
	var logs []jsontext.Value
	if rawLogs, present := object["logs"]; present {
		parsed, ok := parseJSONArray(rawLogs)
		if !ok {
			return nil, errors.New("invalid proxy logs")
		}
		logs = parsed
	}
	delete(object, "logs")
	reportsState := &reportsState{base: object, logs: logs}
	initial := reportSnapshot(reportsState)
	if err := writer(proxyDirectory(state), initial); err != nil {
		return nil, err
	}
	pending := newPendingReports()
	reports := &Reports{
		state: reportsState, pending: pending, writer: writer,
		done: make(chan struct{}), dir: proxyDirectory(state),
	}
	go func() {
		defer close(reports.done)
		for {
			sequence, value, ok := pending.next()
			if !ok {
				return
			}
			if err := writer(reports.dir, value); err != nil {
				reports.state.mu.Lock()
				reports.state.base["log_error"] = mustJSONText("Proxy log storage is unavailable")
				reports.state.mu.Unlock()
			}
			pending.written(sequence)
		}
	}()
	return reports, nil
}

func reportSnapshot(state *reportsState) jsontext.Value {
	object := make(map[string]jsontext.Value, len(state.base)+1)
	for key, value := range state.base {
		object[key] = value
	}
	object["logs"] = rawArray(state.logs)
	return mustJSONText(object)
}

func (r *Reports) snapshot() jsontext.Value {
	r.state.mu.Lock()
	defer r.state.mu.Unlock()
	return reportSnapshot(r.state)
}

func (r *Reports) Close() {
	if r == nil {
		return
	}
	r.close.Do(func() {
		r.pending.close()
		<-r.done
	})
}

func (r *Reports) Flush() {
	value := r.snapshot()
	sequence := r.pending.send(value)
	r.pending.wait(sequence)
}

func (r *Reports) Begin(method, path, model string) uint64 {
	now := uint64(time.Now().Unix())
	r.state.mu.Lock()
	r.state.nextID++
	id := r.state.nextID
	if len(r.state.logs) == 30 {
		r.state.logs = r.state.logs[1:]
	}
	entry := map[string]jsontext.Value{
		"time":        jsontext.Value(strconv.FormatUint(now, 10)),
		"id":          jsontext.Value(strconv.FormatUint(id, 10)),
		"duration_ms": jsontext.Value("null"),
		"call":        mustJSONText(method + " " + path),
		"model":       mustJSONText(model),
		"status":      jsontext.Value("null"),
		"error":       jsontext.Value("null"),
	}
	r.state.logs = append(r.state.logs, mustJSONText(entry))
	value := reportSnapshot(r.state)
	r.state.mu.Unlock()
	r.pending.send(value)
	return id
}

func (r *Reports) Finish(id uint64, status uint16, started time.Time, failure *string) {
	duration := time.Since(started).Milliseconds()
	if duration < 0 {
		duration = 0
	}
	statusRaw := jsontext.Value(strconv.FormatUint(uint64(status), 10))
	durationRaw := jsontext.Value(strconv.FormatInt(duration, 10))
	errorRaw := jsontext.Value("null")
	if failure != nil {
		errorRaw = mustJSONText(*failure)
	}
	r.state.mu.Lock()
	for index, raw := range r.state.logs {
		entry, ok := parseJSONObject(raw)
		if !ok {
			continue
		}
		if entryID, ok := jsonUintValue(entry["id"]); ok && entryID == id {
			entry["status"] = statusRaw
			entry["duration_ms"] = durationRaw
			entry["error"] = errorRaw
			r.state.logs[index] = mustJSONText(entry)
			break
		}
	}
	value := reportSnapshot(r.state)
	r.state.mu.Unlock()
	r.pending.send(value)
}

func writeProxyReport(dir string, value jsontext.Value) error {
	var random [8]byte
	if _, err := rand.Read(random[:]); err != nil {
		return err
	}
	path := filepath.Join(dir, fmt.Sprintf("report-%016x.tmp", binary.BigEndian.Uint64(random[:])))
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return err
	}
	writeErr := func() error {
		if _, err := file.Write(value); err != nil {
			return err
		}
		return file.Close()
	}()
	if writeErr == nil {
		writeErr = os.Rename(path, filepath.Join(dir, "status.json"))
	} else {
		_ = file.Close()
	}
	if writeErr != nil {
		_ = os.Remove(path)
	}
	return writeErr
}

// Owner coordinates the shared listener, control socket and lease.
type Owner struct {
	stateDir   string
	path       string
	control    *net.UnixListener
	listener   *Listener
	lease      *Lease
	stopCh     chan struct{}
	done       chan struct{}
	stopClosed sync.Once
}

func StartOwner(state string, lease *Lease, listener *Listener) (*Owner, error) {
	path := filepath.Join(proxyDirectory(state), "control.sock")
	info, err := os.Lstat(path)
	switch {
	case err == nil && info.Mode()&os.ModeSocket != 0:
		if err := os.Remove(path); err != nil {
			listener.Stop()
			return nil, err
		}
	case err == nil:
		listener.Stop()
		return nil, errors.New("proxy control path is not a socket")
	case errors.Is(err, fs.ErrNotExist):
	default:
		listener.Stop()
		return nil, err
	}
	control, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		listener.Stop()
		return nil, err
	}
	if err := os.Chmod(path, 0o600); err != nil {
		cleanup.Close(control)
		listener.Stop()
		return nil, err
	}
	owner := &Owner{
		stateDir: state, path: path, control: control, listener: listener, lease: lease,
		stopCh: make(chan struct{}), done: make(chan struct{}),
	}
	go owner.run()
	return owner, nil
}

func (o *Owner) run() {
	defer close(o.done)
	var acknowledgement net.Conn
	for {
		select {
		case <-o.stopCh:
			goto cleanup
		default:
		}
		connection, err := o.control.AcceptUnix()
		if err != nil {
			break
		}
		_ = connection.SetReadDeadline(time.Now().Add(250 * time.Millisecond))
		var command [4]byte
		_, err = io.ReadFull(connection, command[:])
		_ = connection.SetReadDeadline(time.Time{})
		if err == nil && string(command[:]) == "stop" {
			acknowledgement = connection
			break
		}
		cleanup.Close(connection)
	}
cleanup:
	o.listener.Stop()
	// Close before the lease ends: closing unlinks the socket path.
	_ = o.control.Close()
	_ = os.Remove(o.path)
	o.lease.release()
	if acknowledgement != nil {
		cleanup.Close(acknowledgement)
	}
}

func (o *Owner) Stop() {
	if o == nil {
		return
	}
	o.stopClosed.Do(func() { close(o.stopCh) })
	_ = o.control.SetDeadline(time.Now())
	<-o.done
}

// StopShared stops the listener that owns state, if any.
func StopShared(state string, timeout time.Duration) error {
	live, err := proxyRunning(state)
	if err != nil {
		return err
	}
	if !live {
		return nil
	}
	path := filepath.Join(proxyDirectory(state), "control.sock")
	dialer := net.Dialer{Timeout: timeout}
	connection, err := dialer.Dial("unix", path)
	if err != nil {
		return err
	}
	defer cleanup.Close(connection)
	if timeout > 0 {
		_ = connection.SetDeadline(time.Now().Add(timeout))
	}
	if _, err := connection.Write([]byte("stop")); err != nil {
		return err
	}
	var byteBuffer [1]byte
	if _, err := connection.Read(byteBuffer[:]); err != nil && !errors.Is(err, io.EOF) {
		return err
	}
	return nil
}
