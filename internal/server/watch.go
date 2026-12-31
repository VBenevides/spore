package server

import (
	"fmt"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// watches are the live stores of the current application. A nil channel is an
// absent store.
type watches struct {
	questions <-chan harness.QuestionState
	tasks     <-chan protocol.TaskBoard
	jobs      <-chan uint64
	models    <-chan struct{} // a background model list changed
	jobUpdate <-chan jobUpdate
	jobsDirty bool
	close     []func()
}

// subscribe takes the current value, so only later changes are events.
func subscribe[T any](watch *watches, subscription *harness.Subscription[T]) <-chan T {
	<-subscription.Values
	watch.close = append(watch.close, subscription.Close)
	return subscription.Values
}

// watch subscribes to the stores of the current application.
func (s *Server) watch() {
	s.unwatch()
	if s.app == nil {
		return
	}
	if questions := s.app.Questions(); questions != nil {
		s.watched.questions = subscribe(&s.watched, questions.Subscribe())
	}
	if tasks := s.app.Tasks(); tasks != nil {
		s.watched.tasks = subscribe(&s.watched, tasks.Subscribe())
	}
	if jobs := s.app.Jobs(); jobs != nil {
		s.watched.jobs = subscribe(&s.watched, jobs.Subscribe())
	}
	_, changes, release := harness.SubscribeCompatibleDiscovery()
	s.watched.models, s.watched.close = changes, append(s.watched.close, release)
}

func (s *Server) unwatch() {
	for _, release := range s.watched.close {
		release()
	}
	s.watched = watches{}
}

// emitStores reports the task board and the jobs to a client that initializes.
func (s *Server) emitStores() error {
	if tasks := s.app.Tasks(); tasks != nil {
		board, err := tasks.Read(s.sessionID())
		if err != nil {
			return err
		}
		if err := s.emitCore(nil, protocol.TasksStateEvent{Board: board}); err != nil {
			return err
		}
	}
	// Session switches also reach here without replacing the application.
	// Retire the old result channel even if the session ID is reused.
	s.watched.jobUpdate = nil
	s.watched.jobsDirty = false
	s.queueJobs(true, true)
	return nil
}

// jobUpdate belongs to one watch generation. Replacing the watch drops stale
// results, including when a session is left and then reopened with the same ID.
type jobUpdate struct {
	session string
	listed  []protocol.JobSummary
	claimed []protocol.JobSummary
	saved   bool
	err     error
}

// emitJobs reports the job list. A running turn must not claim completions.
func (s *Server) emitJobs(claim bool) error {
	s.queueJobs(claim, false)
	return nil
}

// queueJobs keeps directory reads and durable notification acknowledgements off
// the request loop. Updates arriving during a read coalesce into one follow-up.
func (s *Server) queueJobs(claim, saved bool) {
	if s.watched.jobUpdate != nil {
		s.watched.jobsDirty = true
		return
	}
	jobs := s.app.Jobs()
	if jobs == nil {
		return
	}
	session := jobs.Session()
	s.startJobUpdate(func() jobUpdate {
		update := jobUpdate{session: session, saved: saved}
		update.listed, update.err = jobs.List(session)
		if update.err == nil && claim {
			update.claimed, update.err = jobs.ClaimCompletions(session)
		}
		return update
	})
}

func (s *Server) startJobUpdate(read func() jobUpdate) {
	updates := make(chan jobUpdate, 1)
	s.watched.jobUpdate = updates
	s.lookups.Add(1)
	go func() {
		defer s.lookups.Done()
		// The buffer lets the worker exit after shutdown or a session switch.
		updates <- read()
	}()
}

// finishJobs is called only by the request loop, which owns event ordering.
func (s *Server) finishJobs(update jobUpdate) error {
	s.watched.jobUpdate = nil
	dirty := s.watched.jobsDirty
	s.watched.jobsDirty = false
	if update.session != s.sessionID() {
		return nil
	}
	if update.err != nil {
		return s.emitCore(nil, protocol.JobStorageErrorEvent{SessionID: update.session, Message: update.err.Error()})
	}
	if err := s.emitCore(nil, protocol.JobsStateEvent{SessionID: update.session, Jobs: update.listed}); err != nil {
		return err
	}
	if update.saved && len(update.claimed) > 0 {
		// Only fixed text and a count: details remain in the jobs panel. Unlike
		// job output, this metadata needs no additional secret discovery scan.
		message := fmt.Sprintf("Saved job outcomes: %d finished jobs. See /jobs for details.", len(update.claimed))
		if err := s.emitCore(nil, protocol.NoticeEvent{Message: message}); err != nil {
			return err
		}
	} else {
		for _, job := range update.claimed {
			if err := s.emitCore(nil, protocol.JobCompletedEvent{Job: job}); err != nil {
				return err
			}
		}
	}
	if dirty {
		s.queueJobs(!s.running, false)
	}
	return nil
}
