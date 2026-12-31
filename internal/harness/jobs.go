// Session-owned, bounded background jobs.
package harness

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	jobSilence          = 300_000 * time.Millisecond
	jobStallKill        = 900_000 * time.Millisecond
	jobWaitRecheckEvery = 30 * time.Second
)

var jobStatusWords = map[protocol.JobStatus]string{
	protocol.JobRunning: "Running", protocol.JobSucceeded: "Succeeded", protocol.JobFailed: "Failed",
	protocol.JobTimedOut: "TimedOut", protocol.JobStalled: "Stalled", protocol.JobBlocked: "Blocked",
	protocol.JobCancelled: "Cancelled", protocol.JobInterrupted: "Interrupted",
}

type jobEntry struct {
	record jobRecord
	ctx    context.Context
	cancel context.CancelFunc
	// done closes when the worker ends. It is nil for a restored record.
	done chan struct{}
}

func (e *jobEntry) cancelled() bool { return e.ctx.Err() != nil }

func (e *jobEntry) summary() protocol.JobSummary { return e.record.summary(e.cancelled()) }

type sessionJobs struct {
	id          string
	store       *jobStore
	environment sandbox.Environment
	stop        context.Context
	cancel      context.CancelFunc
	notify      func()

	mu       sync.Mutex
	entries  map[string]*jobEntry
	sequence uint64
	failure  error
	// closed means that the session lock is released.
	closed bool
}

func openSessionJobs(stateDir, id string, environment sandbox.Environment, notify func()) (*sessionJobs, error) {
	store, records, err := openJobStore(stateDir, id)
	if err != nil {
		return nil, err
	}
	sequence, err := store.restore(records)
	if err == nil {
		records, err = store.prune(records, models.Now())
	}
	if err == nil {
		records, err = store.makeRoom(records)
	}
	if err != nil {
		return nil, errors.Join(err, store.close())
	}
	stop, cancel := context.WithCancel(context.Background())
	s := &sessionJobs{id: id, store: store, environment: environment, stop: stop, cancel: cancel,
		notify: notify, entries: map[string]*jobEntry{}, sequence: sequence}
	for _, record := range records {
		ctx, cancel := context.WithCancel(stop)
		s.entries[record.ID] = &jobEntry{record: record, ctx: ctx, cancel: cancel}
	}
	return s, nil
}

// ordered lists the entries by identity. The caller holds mu.
func (s *sessionJobs) ordered() []*jobEntry {
	var out []*jobEntry
	for _, id := range slices.Sorted(maps.Keys(s.entries)) {
		out = append(out, s.entries[id])
	}
	return out
}

// poison stops the session after storage can no longer be trusted.
func (s *sessionJobs) poison(message string, err error) {
	s.failure = fmt.Errorf("%s: %w", message, err)
	s.cancel()
}

func (s *sessionJobs) save(entry *jobEntry, record jobRecord) error {
	if err := s.store.save(&record); err != nil {
		return err
	}
	entry.record = record
	return nil
}

// stalled notes output silence. True means that nothing else applies now.
func (s *sessionJobs) stalled(entry *jobEntry) bool {
	if entry.record.Kind != protocol.KindJob {
		return false
	}
	idle, ok := s.store.outputIdle(entry.record.ID)
	if !ok {
		return false
	}
	record := entry.record
	if idle >= jobSilence && record.Status == protocol.JobRunning {
		message := fmt.Sprintf("no output for %d s", int(jobSilence/time.Second))
		record.Status, record.Error = protocol.JobStalled, &message
		_ = s.save(entry, record)
		return true
	}
	if idle < jobSilence && record.Status == protocol.JobStalled {
		record.Status, record.Error = protocol.JobRunning, nil
		_ = s.save(entry, record)
	}
	if idle >= jobStallKill && entry.record.Status == protocol.JobStalled {
		entry.cancel()
		return true
	}
	return false
}

// reconcile fails a live record whose recorded process group is gone and whose
// worker ended, and stalls silent jobs. The caller holds mu.
func (s *sessionJobs) reconcile() {
	for _, entry := range s.ordered() {
		if !liveJob(entry.record.Status) || s.stalled(entry) {
			continue
		}
		// A live worker reports its own outcome.
		if entry.done != nil {
			select {
			case <-entry.done:
			default:
				continue
			}
		}
		pid, start, ok := s.store.recordedGroup(entry.record.ID)
		if !ok || sandbox.GroupAlive(pid) && sameGroup(pid, start) {
			continue
		}
		s.sequence++
		record := entry.record
		message := "stale: the recorded process group is gone"
		record.Sequence, record.Status, record.FinishedAt, record.Error = s.sequence, protocol.JobFailed, models.Now(), &message
		_ = s.save(entry, record)
		entry.cancel()
	}
}

// blockDependents ends the jobs whose precondition failed. The caller holds mu.
func (s *sessionJobs) blockDependents(provider jobRecord) {
	for _, entry := range s.ordered() {
		record := entry.record
		if !liveJob(record.Status) || record.Kind != protocol.KindJob || !slices.Contains(record.DependsOn, provider.ID) {
			continue
		}
		entry.cancel()
		message := fmt.Sprintf("blocked: dependency %s ended as %s; this job never ran",
			provider.ID, strings.ToLower(jobStatusWords[provider.Status]))
		record.Status, record.Sequence, record.FinishedAt, record.Error = protocol.JobBlocked, s.sequence+1, models.Now(), &message
		if err := s.save(entry, record); err != nil {
			s.poison("blocked job could not be saved", err)
			return
		}
		s.sequence = record.Sequence
	}
}

// run executes one job. A backend panic must not bypass durable completion, and
// its payload can hold secrets, so it is dropped.
func (s *sessionJobs) run(entry *jobEntry, operation sandbox.Operation) {
	defer close(entry.done)
	var output sandbox.Output
	var err error
	returned := false
	defer func() {
		if panicked := recover(); panicked != nil {
			err = &sandbox.Error{Kind: sandbox.KindFailed, Message: "job worker panicked before reporting an outcome"}
		} else if !returned {
			err = &sandbox.Error{Kind: sandbox.KindFailed, Message: "job worker stopped before reporting an outcome"}
		}
		s.finish(entry, output, err)
	}()
	output, err = s.environment.Execute(entry.ctx, operation)
	returned = true
}

func applyJobOutcome(record *jobRecord, output sandbox.Output, err error, cancelled bool) {
	if err != nil {
		record.Status = protocol.JobFailed
		if errors.Is(err, sandbox.ErrCancelled) {
			record.Status = protocol.JobCancelled
		}
		message := []rune(err.Error())
		text := string(message[:min(len(message), 1000)])
		record.Error = &text
		return
	}
	switch {
	// A cancel stays a cancel even when the process exited clean.
	case cancelled || output.ExitCode == 130:
		record.Status = protocol.JobCancelled
	// A command that returns 124 by itself reports Failed.
	case output.ExitCode == 124 && strings.Contains(output.Stderr, "command deadline exceeded"):
		record.Status = protocol.JobTimedOut
	case output.ExitCode == 0:
		record.Status = protocol.JobSucceeded
	default:
		record.Status = protocol.JobFailed
	}
	record.Output = &output
}

// A job that listens on a port is usually a service.
func addPortWarning(record *jobRecord, ports []uint16) {
	if len(ports) == 0 {
		return
	}
	listed := make([]string, len(ports))
	for index, port := range ports {
		listed[index] = strconv.Itoa(int(port))
	}
	warning := fmt.Sprintf("port %s is listening; start this work with service start so it survives the turn",
		strings.Join(listed, ", "))
	if record.Error != nil {
		warning = *record.Error + "\n" + warning
	}
	record.Error = &warning
}

func (s *sessionJobs) finish(entry *jobEntry, output sandbox.Output, err error) {
	defer entry.cancel()
	s.mu.Lock()
	cancelled := entry.cancelled()
	// An evicted or blocked job already has its terminal state.
	if s.failure != nil || s.entries[entry.record.ID] != entry || entry.record.Status == protocol.JobBlocked {
		if s.entries[entry.record.ID] == entry {
			if failure := s.store.clearLive(entry.record.ID); failure != nil && s.failure == nil {
				s.poison("job live output could not be cleared", failure)
			}
		}
		s.mu.Unlock()
		return
	}
	record := entry.record
	record.Sequence = s.sequence + 1
	if record.Status == protocol.JobStalled {
		// The stall notice described a live job.
		record.Error = nil
	}
	applyJobOutcome(&record, output, err, cancelled)
	if record.Kind == protocol.KindJob && (record.Status == protocol.JobCancelled || record.Status == protocol.JobTimedOut) {
		// Name the port before the live files are cleared.
		addPortWarning(&record, s.store.recordedPorts(record.ID))
	}
	record.FinishedAt = models.Now()
	if failure := s.save(entry, record); failure != nil {
		s.poison("job outcome could not be saved", failure)
	} else {
		s.sequence = record.Sequence
		if failure := s.store.clearLive(record.ID); failure != nil {
			s.poison("job live output could not be cleared", failure)
		}
	}
	if record.Kind == protocol.KindJob && (record.Status == protocol.JobTimedOut ||
		record.Status == protocol.JobFailed || record.Status == protocol.JobCancelled) {
		s.blockDependents(record)
	}
	s.mu.Unlock()
	s.notify()
}

// waits returns the worker channels. The caller holds mu.
func (s *sessionJobs) waits() []chan struct{} {
	var out []chan struct{}
	for _, entry := range s.ordered() {
		if entry.done != nil {
			out = append(out, entry.done)
		}
	}
	return out
}

func (s *sessionJobs) shutdown() error {
	s.cancel()
	s.mu.Lock()
	waits := s.waits()
	s.mu.Unlock()
	for _, done := range waits {
		<-done
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.closed = true
	if err := s.store.close(); err != nil {
		s.failure = errors.Join(s.failure, err)
	}
	return s.failure
}

// Jobs owns the background jobs of the selected session. Shutdown must be
// called to stop its processes.
type Jobs struct {
	stateDir    string
	environment sandbox.Environment
	revision    atomic.Uint64
	changed     *latestWatch[uint64]

	mu      sync.RWMutex
	current *sessionJobs
	turn    string
	// switching serializes Select and Shutdown.
	switching sync.Mutex
}

// OpenJobs loads and locks the job records of one session.
func OpenJobs(stateDir, session string, environment sandbox.Environment) (*Jobs, error) {
	j := &Jobs{stateDir: stateDir, environment: environment,
		changed: newLatestWatch(uint64(0), func(v uint64) uint64 { return v })}
	current, err := openSessionJobs(stateDir, session, environment, j.notify)
	if err != nil {
		return nil, err
	}
	j.current = current
	return j, nil
}

func (j *Jobs) notify() { j.changed.publish(j.revision.Add(1)) }

// Subscribe reports job changes.
func (j *Jobs) Subscribe() *Subscription[uint64] { return j.changed.subscribe() }

// Select stops the jobs of the current session and opens another one.
func (j *Jobs) Select(session string) error {
	j.switching.Lock()
	defer j.switching.Unlock()
	next, err := openSessionJobs(j.stateDir, session, j.environment, j.notify)
	if err != nil {
		return err
	}
	if err := j.active().shutdown(); err != nil {
		return errors.Join(err, next.store.close())
	}
	j.mu.Lock()
	j.current, j.turn = next, ""
	j.mu.Unlock()
	j.notify()
	return nil
}

// Shutdown stops all jobs of the session and waits for their processes.
func (j *Jobs) Shutdown() error {
	j.switching.Lock()
	defer j.switching.Unlock()
	return j.active().shutdown()
}

func (j *Jobs) active() *sessionJobs {
	j.mu.RLock()
	defer j.mu.RUnlock()
	return j.current
}

// SetTurn records the server turn that owns new work.
func (j *Jobs) SetTurn(turn string) {
	j.mu.Lock()
	defer j.mu.Unlock()
	j.turn = turn
}

// CurrentTurn is empty before the first prompt and after a session change.
func (j *Jobs) CurrentTurn() string {
	j.mu.RLock()
	defer j.mu.RUnlock()
	return j.turn
}

// Session is the selected session.
func (j *Jobs) Session() string { return j.active().id }

// locked returns the healthy selected session with its lock held.
func (j *Jobs) locked(session string) (*sessionJobs, error) {
	s := j.active()
	if s.id != session {
		return nil, errors.New("stale job session identity")
	}
	s.mu.Lock()
	if s.failure != nil {
		s.mu.Unlock()
		return nil, s.failure
	}
	if s.closed {
		s.mu.Unlock()
		return nil, errors.New("job session is closed")
	}
	return s, nil
}

func (s *sessionJobs) entry(id string) (*jobEntry, error) {
	if entry := s.entries[id]; entry != nil {
		return entry, nil
	}
	return nil, fmt.Errorf("job %s does not exist in session %s", id, s.id)
}

// ClaimCompletions returns each finished job of the last day once. Release the
// store lock between durable writes so a backlog cannot monopolize the store.
func (j *Jobs) ClaimCompletions(session string) ([]protocol.JobSummary, error) {
	s, err := j.locked(session)
	if err != nil {
		return nil, err
	}
	var pending []*jobEntry
	for _, entry := range s.ordered() {
		if !liveJob(entry.record.Status) && !entry.record.Notified {
			pending = append(pending, entry)
		}
	}
	s.mu.Unlock()
	now := models.Now()
	claimed := []protocol.JobSummary{}
	for _, entry := range pending {
		job, err := func() (*protocol.JobSummary, error) {
			current, err := j.locked(session)
			if err != nil {
				return nil, err
			}
			defer current.mu.Unlock()
			if current != s {
				return nil, errors.New("stale job session identity")
			}
			record := entry.record
			if current.entries[record.ID] != entry || liveJob(record.Status) || record.Notified {
				return nil, nil
			}
			record.Notified = true
			if err := current.save(entry, record); err != nil {
				return nil, err
			}
			if record.expired(now) {
				return nil, nil
			}
			summary := record.summary(false)
			return &summary, nil
		}()
		if err != nil {
			return nil, err
		}
		if job != nil {
			claimed = append(claimed, *job)
		}
	}
	slices.SortStableFunc(claimed, func(a, b protocol.JobSummary) int { return cmp.Compare(a.Sequence, b.Sequence) })
	return claimed, nil
}

// RetireStale closes the retired continuations that another turn owns.
func (j *Jobs) RetireStale(session, keepTurn string) (int, error) {
	s, err := j.locked(session)
	if err != nil {
		return 0, err
	}
	defer s.mu.Unlock()
	count := 0
	for _, entry := range s.ordered() {
		record := entry.record
		if record.OwnerTurn == keepTurn || record.Delivery != deliveryPending &&
			record.Delivery != deliveryClaimed && record.Delivery != deliveryPaused {
			continue
		}
		record.Delivery = deliveryAcknowledged
		if err := s.save(entry, record); err != nil {
			return count, err
		}
		count++
	}
	return count, nil
}

// List returns the jobs of the selected session.
func (j *Jobs) List(session string) ([]protocol.JobSummary, error) {
	s, err := j.locked(session)
	if err != nil {
		return nil, err
	}
	defer s.mu.Unlock()
	s.reconcile()
	out := []protocol.JobSummary{}
	for _, entry := range s.ordered() {
		out = append(out, entry.summary())
	}
	return out, nil
}

// Start runs a job with a deadline.
func (j *Jobs) Start(session, id, command string, timeoutMS uint64, dependsOn []string) (protocol.JobSummary, error) {
	return j.start(session, id, command, timeoutMS, protocol.KindJob, dependsOn)
}

// StartService runs work without a deadline until the session ends.
func (j *Jobs) StartService(session, id, command string) (protocol.JobSummary, error) {
	return j.start(session, id, command, 0, protocol.KindService, nil)
}

func validateJobStart(id, command string, timeoutMS uint64, kind protocol.JobKind) error {
	switch {
	case !validJobID(id, 64):
		return errors.New("jobs start requires a non-empty id of at most 64 safe characters")
	case command == "" || len(command) > 16_384 || strings.ContainsRune(command, 0):
		return errors.New("jobs start command must be 1..16384 bytes without NUL")
	case kind == protocol.KindJob && (timeoutMS < 1 || timeoutMS > MaxJobTimeoutMS):
		return errors.New("jobs start timeout_ms must be between 1 and 86400000")
	case kind == protocol.KindService && timeoutMS != 0:
		return errors.New("a service has no timeout_ms; it runs until the session ends")
	}
	return nil
}

// makeRoom evicts one announced record when the history is full and checks
// both limits. Active and unconsumed records are never evicted.
func (s *sessionJobs) makeRoom(kind protocol.JobKind) error {
	if len(s.entries) >= maxJobRecords {
		var victim *jobEntry
		for _, entry := range s.ordered() {
			record := &entry.record
			if record.reclaimable() && (victim == nil || record.FinishedAt < victim.record.FinishedAt ||
				record.FinishedAt == victim.record.FinishedAt && record.Sequence < victim.record.Sequence) {
				victim = entry
			}
		}
		if victim != nil {
			if err := s.store.remove(victim.record.ID); err != nil {
				return err
			}
			delete(s.entries, victim.record.ID)
		}
	}
	running := 0
	for _, entry := range s.entries {
		if liveJob(entry.record.Status) && entry.record.Kind == kind {
			running++
		}
	}
	if kind == protocol.KindJob && running >= protocol.MaxRunningJobs {
		return fmt.Errorf("job limit reached: a session may run at most %d jobs", protocol.MaxRunningJobs)
	}
	if kind == protocol.KindService && running >= protocol.MaxRunningServices {
		return fmt.Errorf("service limit reached: a session may run at most %d services", protocol.MaxRunningServices)
	}
	if len(s.entries) >= maxJobRecords {
		return errors.New("job history limit reached; remove settled jobs first")
	}
	return nil
}

func (s *sessionJobs) checkDependencies(id string, dependsOn []string) error {
	if slices.Contains(dependsOn, id) {
		return errors.New("a job cannot depend on itself")
	}
	for _, dependency := range dependsOn {
		entry := s.entries[dependency]
		if entry == nil {
			return fmt.Errorf("depends_on names unknown id %s", dependency)
		}
		if !liveJob(entry.record.Status) {
			return fmt.Errorf("depends_on id %s already ended as %s", dependency, jobStatusWords[entry.record.Status])
		}
	}
	return nil
}

func jobPreview(command string) string {
	runes := []rune(command)
	runes = runes[:min(len(runes), 160)]
	for index, r := range runes {
		if unicode.IsControl(r) {
			runes[index] = ' '
		}
	}
	return string(runes)
}

func (j *Jobs) start(session, id, command string, timeoutMS uint64, kind protocol.JobKind, dependsOn []string) (protocol.JobSummary, error) {
	var none protocol.JobSummary
	if err := validateJobStart(id, command, timeoutMS, kind); err != nil {
		return none, err
	}
	s, err := j.locked(session)
	if err != nil {
		return none, err
	}
	defer s.mu.Unlock()
	if entry := s.entries[id]; entry != nil {
		record := entry.record
		if record.Command != command || record.TimeoutMS != timeoutMS || record.Kind != kind {
			return none, errors.New("job request identity was reused with different inputs")
		}
		return entry.summary(), nil
	}
	if s.stop.Err() != nil {
		return none, errors.New("job session is stopping")
	}
	if err := s.makeRoom(kind); err != nil {
		return none, err
	}
	// The lock is held, so no dependency can end between check and write.
	if err := s.checkDependencies(id, dependsOn); err != nil {
		return none, err
	}
	record := jobRecord{SessionID: session, ID: id, Kind: kind, DependsOn: slices.Clone(dependsOn),
		Command: command, CommandPreview: jobPreview(command), TimeoutMS: timeoutMS,
		Status: protocol.JobRunning, StartedAt: models.Now(), Delivery: deliveryNone}
	// Live files of an earlier job with this identity must not describe this one.
	if err := s.store.clearLive(id); err != nil {
		s.poison("job live output could not be cleared", err)
		j.notify()
		return none, err
	}
	if err := s.store.save(&record); err != nil {
		s.poison("job start could not be saved", err)
		j.notify()
		return none, err
	}
	ctx, cancel := context.WithCancel(s.stop)
	entry := &jobEntry{record: record, ctx: ctx, cancel: cancel, done: make(chan struct{})}
	s.entries[id] = entry
	summary := record.summary(false)
	go s.run(entry, sandbox.Operation{Kind: sandbox.OpManagedShell, Command: command,
		TimeoutMS: timeoutMS, Live: s.store.liveBase(id)})
	j.notify()
	return summary, nil
}

// Status reconciles and reports one job.
func (j *Jobs) Status(session, id string) (protocol.JobSummary, error) {
	s, err := j.locked(session)
	if err != nil {
		return protocol.JobSummary{}, err
	}
	defer s.mu.Unlock()
	s.reconcile()
	entry, err := s.entry(id)
	if err != nil {
		return protocol.JobSummary{}, err
	}
	return entry.summary(), nil
}

// JobResult is the saved outcome of one job of the selected session.
type JobResult struct {
	Job    protocol.JobSummary `json:"job"`
	Output *sandbox.Output     `json:"output"`
	Error  *string             `json:"error"`
}

// Output returns the saved outcome.
func (j *Jobs) Output(session, id string) (JobResult, error) {
	s, err := j.locked(session)
	if err != nil {
		return JobResult{}, err
	}
	defer s.mu.Unlock()
	entry, err := s.entry(id)
	if err != nil {
		return JobResult{}, err
	}
	return JobResult{entry.summary(), entry.record.Output, entry.record.Error}, nil
}

// Cancel stops one live job.
func (j *Jobs) Cancel(session, id string) (protocol.JobSummary, error) {
	s, err := j.locked(session)
	if err != nil {
		return protocol.JobSummary{}, err
	}
	defer s.mu.Unlock()
	entry, err := s.entry(id)
	if err != nil {
		return protocol.JobSummary{}, err
	}
	if liveJob(entry.record.Status) {
		entry.cancel()
	}
	return entry.summary(), nil
}

// StopAllServices cancels every live service. Jobs stay.
func (j *Jobs) StopAllServices() ([]protocol.JobSummary, error) {
	s, err := j.locked(j.Session())
	if err != nil {
		return nil, err
	}
	defer s.mu.Unlock()
	stopped := []protocol.JobSummary{}
	for _, entry := range s.ordered() {
		if entry.record.Kind == protocol.KindService && liveJob(entry.record.Status) {
			entry.cancel()
			stopped = append(stopped, entry.summary())
		}
	}
	return stopped, nil
}

// StopRunning cancels every live job now. The returned function waits for the
// processes to end.
func (j *Jobs) StopRunning() (func() error, error) {
	s, err := j.locked(j.Session())
	if err != nil {
		return nil, err
	}
	defer s.mu.Unlock()
	var waits []chan struct{}
	for _, entry := range s.ordered() {
		if !liveJob(entry.record.Status) {
			continue
		}
		entry.cancel()
		// A cancellation must not continue the conversation.
		if entry.record.Delivery == deliveryPending {
			entry.record.Delivery = deliveryAcknowledged
		}
		if entry.done != nil {
			waits = append(waits, entry.done)
		}
	}
	return func() error {
		for _, done := range waits {
			<-done
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		return s.failure
	}, nil
}

// CancelRunning stops every live job and waits.
func (j *Jobs) CancelRunning() error {
	wait, err := j.StopRunning()
	if err != nil {
		return err
	}
	return wait()
}

// Wait returns when the job leaves the running state or the wait expires.
func (j *Jobs) Wait(ctx context.Context, session, id string, waitMS uint64) (protocol.JobSummary, error) {
	var none protocol.JobSummary
	if waitMS > MaxJobWaitMS {
		return none, questionDenied(fmt.Sprintf("job wait must be at most %d milliseconds", MaxJobWaitMS))
	}
	deadline := time.NewTimer(time.Duration(waitMS) * time.Millisecond)
	defer deadline.Stop()
	recheck := time.NewTicker(jobWaitRecheckEvery)
	defer recheck.Stop()
	changed := j.Subscribe()
	defer changed.Close()
	for {
		status, err := j.Status(session, id)
		if err != nil || status.Status != protocol.JobRunning {
			return status, err
		}
		select {
		case <-ctx.Done():
			return none, sandbox.ErrCancelled
		case <-deadline.C:
			return j.Status(session, id)
		case <-recheck.C:
		case <-changed.Values:
		}
	}
}
