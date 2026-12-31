package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func TestResumeNotificationEligibility(t *testing.T) {
	s, add := reconcileSession(t)
	jobs := &Jobs{current: s}
	for _, tc := range []struct {
		id       string
		notified any
		status   protocol.JobStatus
		expired  bool
	}{
		{"missing", nil, protocol.JobFailed, false},
		{"false", false, protocol.JobFailed, false},
		{"true", true, protocol.JobFailed, false},
		{"expired", false, protocol.JobFailed, true},
		{"running", false, protocol.JobRunning, false},
		{"stalled", false, protocol.JobStalled, false},
	} {
		fixtureStatus := tc.status
		if fixtureStatus == protocol.JobStalled {
			fixtureStatus = protocol.JobRunning
		}
		entry := add(tc.id, fixtureStatus, protocol.KindJob)
		entry.record.Status = tc.status
		if liveJob(tc.status) {
			entry.record.Sequence, entry.record.FinishedAt = 0, 0
		}
		data, err := protocol.Encode(entry.record)
		must(t, err)
		var fields map[string]jsontext.Value
		must(t, json.Unmarshal(data, &fields))
		if tc.notified == nil {
			delete(fields, "notified")
		} else {
			fields["notified"], err = json.Marshal(tc.notified)
			must(t, err)
		}
		data, err = json.Marshal(fields)
		must(t, err)
		entry.record, err = decodeJobRecord(data)
		must(t, err)
		if tc.expired {
			entry.record.FinishedAt = models.Now() - jobRetention - 1
		}
		must(t, s.store.save(&entry.record))
	}
	claimed, err := jobs.ClaimCompletions("session")
	must(t, err)
	if len(claimed) != 2 || claimed[0].ID != "false" || claimed[1].ID != "missing" {
		t.Fatal("incorrect notification eligibility", claimed)
	}
	for _, id := range []string{"missing", "false", "true", "expired"} {
		record, err := readJobFile(s.store.root + "/" + id + ".json")
		must(t, err)
		if !record.Notified {
			t.Fatal("notification acknowledgement was not durable", id)
		}
	}
	for _, id := range []string{"running", "stalled"} {
		if s.entries[id].record.Notified {
			t.Fatal("live job was claimed", id)
		}
	}
	if again, err := jobs.ClaimCompletions("session"); err != nil || len(again) != 0 {
		t.Fatal("completion was repeated", again, err)
	}
}

func TestConcurrentCompletionClaimsAnnounceOnce(t *testing.T) {
	s, add := reconcileSession(t)
	jobs := &Jobs{current: s}
	const count = 32
	for i := range count {
		add(fmt.Sprintf("job-%02d", i), protocol.JobFailed, protocol.KindJob)
	}
	results := make(chan []protocol.JobSummary, 4)
	failures := make(chan error, 4)
	start := make(chan struct{})
	var workers sync.WaitGroup
	for range 4 {
		workers.Add(1)
		go func() {
			defer workers.Done()
			<-start
			claimed, err := jobs.ClaimCompletions("session")
			results <- claimed
			failures <- err
		}()
	}
	close(start)
	workers.Wait()
	close(results)
	close(failures)
	for err := range failures {
		must(t, err)
	}
	seen := map[string]bool{}
	for claimed := range results {
		for _, job := range claimed {
			if seen[job.ID] {
				t.Fatal("concurrent claims duplicated a notice", job.ID)
			}
			seen[job.ID] = true
		}
	}
	if len(seen) != count {
		t.Fatal("completion notices lost", len(seen))
	}
}
