package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"testing"
)

// fakeBrowser is an in-memory worker. No browser process starts in these tests.
type fakeBrowser struct {
	calls, closes int
	closeErr      *EngineError
	execute       func(context.Context) (BrowserReply, *EngineError)
}

func (f *fakeBrowser) Execute(ctx context.Context, _ jsontext.Value) (BrowserReply, *EngineError) {
	f.calls++
	if f.execute != nil {
		return f.execute(ctx)
	}
	return BrowserReply{Value: jsontext.Value(`false`), Stopped: true, Healthy: true}, nil
}

func (f *fakeBrowser) Close(context.Context) *EngineError { f.closes++; return f.closeErr }

type browserFixture struct {
	gate    *StageGate
	admin   *StageController
	session *BrowserSession
	c       *BrowserController
	workers []*fakeBrowser
}

func newBrowserFixture(t *testing.T, id string) *browserFixture {
	t.Helper()
	f := &browserFixture{}
	f.gate, f.admin = stageFixture(t)
	if err := f.gate.SetStage(f.admin, BrowserFixtures); err != nil {
		t.Fatal(err)
	}
	var err *EngineError
	f.session, f.c, err = NewBrowserSession(t.Context(), f.gate, 1, id, true,
		func(context.Context, context.Context, BrowserReference) (BrowserWorker, *EngineError) {
			worker := &fakeBrowser{}
			f.workers = append(f.workers, worker)
			return worker, nil
		})
	if err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *browserFixture) start(t *testing.T, fresh bool) BrowserReference {
	t.Helper()
	reference, err := f.session.Start(t.Context(), f.c, fresh)
	if err != nil {
		t.Fatal(err)
	}
	return reference
}

func (f *browserFixture) execute(ctx context.Context, reference BrowserReference) *EngineError {
	_, err := f.session.Execute(ctx, f.c, reference, jsontext.Value(`{}`))
	return err
}

func wantCode(t *testing.T, err *EngineError, code ErrorCode) {
	t.Helper()
	if err == nil || err.Code != code {
		t.Fatalf("error %v, want %v", err, code)
	}
}

func TestBrowserSessionE2ReusesOneWorker(t *testing.T) {
	f := newBrowserFixture(t, "one")
	first := f.start(t, false)
	for range 2 {
		if err := f.execute(t.Context(), first); err != nil {
			t.Fatal(err)
		}
	}
	if f.start(t, false) != first || len(f.workers) != 1 || f.workers[0].calls != 2 {
		t.Fatal("browser was not reused", len(f.workers))
	}
}

// block starts an action that stays in flight until release closes.
func (f *browserFixture) block(t *testing.T, ctx context.Context, reference BrowserReference) (release chan struct{}, done chan *EngineError) {
	t.Helper()
	entered := make(chan struct{})
	release, done = make(chan struct{}), make(chan *EngineError, 1)
	f.workers[len(f.workers)-1].execute = func(context.Context) (BrowserReply, *EngineError) {
		close(entered)
		<-release
		return BrowserReply{Value: jsontext.Value(`true`), Stopped: true, Healthy: true}, nil
	}
	go func() { done <- f.execute(ctx, reference) }()
	<-entered
	return release, done
}

func TestBrowserSessionE3CancelKeepsAHealthyBrowser(t *testing.T) {
	f := newBrowserFixture(t, "one")
	reference := f.start(t, false)
	ctx, cancel := context.WithCancel(t.Context())
	release, done := f.block(t, ctx, reference)
	cancel()
	close(release)
	wantCode(t, <-done, Cancelled)
	f.workers[0].execute = nil
	if err := f.execute(t.Context(), reference); err != nil || len(f.workers) != 1 {
		t.Fatal("healthy browser was discarded", err)
	}
}

func TestBrowserSessionE4E5SessionsStaySeparate(t *testing.T) {
	one, two := newBrowserFixture(t, "one"), newBrowserFixture(t, "two")
	first, second := one.start(t, false), two.start(t, false)
	wantCode(t, two.execute(t.Context(), first), TargetChanged)
	_, err := two.session.Execute(t.Context(), one.c, second, jsontext.Value(`{}`))
	wantCode(t, err, PermissionDenied)
	// Work on another session leaves the first browser in place.
	if err := one.execute(t.Context(), first); err != nil || one.start(t, false) != first || two.workers[0].calls != 0 {
		t.Fatal("sessions share state", err)
	}
}

func TestBrowserSessionE6E7FreshStart(t *testing.T) {
	f := newBrowserFixture(t, "one")
	old := f.start(t, false)
	release, done := f.block(t, t.Context(), old)
	_, err := f.session.Start(t.Context(), f.c, true)
	wantCode(t, err, InputBusy)
	if len(f.workers) != 1 || f.workers[0].closes != 0 {
		t.Fatal("reset did not wait")
	}
	close(release)
	wantCode(t, <-done, Cancelled)
	next := f.start(t, true)
	if next == old || len(f.workers) != 2 || f.workers[0].closes != 1 {
		t.Fatal("no fresh browser", next, len(f.workers))
	}
	wantCode(t, f.execute(t.Context(), old), TargetChanged)
}

func TestBrowserSessionE8CloseCrashAndRevocation(t *testing.T) {
	f := newBrowserFixture(t, "one")
	reference := f.start(t, false)
	for range 2 {
		if err := f.session.Close(t.Context()); err != nil {
			t.Fatal(err)
		}
	}
	wantCode(t, f.execute(t.Context(), reference), TargetChanged)
	if f.workers[0].closes != 1 {
		t.Fatal("close repeated on the worker")
	}

	// A panic is a crash: the handle fails and no action is replayed.
	reference = f.start(t, false)
	f.workers[1].execute = func(context.Context) (BrowserReply, *EngineError) { panic("crash") }
	wantCode(t, f.execute(t.Context(), reference), OutcomeUnknown)
	wantCode(t, f.execute(t.Context(), reference), TargetChanged)
	if f.workers[1].calls != 1 {
		t.Fatal("action replayed")
	}

	// A policy change revokes the live browser, and cleanup still works.
	reference = f.start(t, true)
	if err := f.gate.SetStage(f.admin, CodeOnly); err != nil {
		t.Fatal(err)
	}
	if f.session.Status().State != Failed {
		t.Fatal(f.session.Status())
	}
	wantCode(t, f.execute(t.Context(), reference), TargetChanged)
	if err := f.session.Close(t.Context()); err != nil || f.workers[2].closes != 1 {
		t.Fatal("revoked browser not closed", err)
	}
	_, err := f.session.Start(t.Context(), f.c, false)
	wantCode(t, err, PermissionDenied)
	if len(f.workers) != 3 {
		t.Fatal("browser started under code-only policy")
	}
}

func TestBrowserSessionBoundaries(t *testing.T) {
	f := newBrowserFixture(t, "one")
	var zero BrowserSession
	_, err := zero.Start(t.Context(), f.c, false)
	wantCode(t, err, PermissionDenied)
	wantCode(t, zero.Close(t.Context()), PermissionDenied)
	if json.Unmarshal([]byte(`{}`), &zero) == nil {
		t.Fatal("restored a browser session")
	}
	_, _, err = NewBrowserSession(t.Context(), nil, 0, "one", true, nil)
	wantCode(t, err, InvalidRequest)

	for name, test := range map[string]struct {
		enabled bool
		factory BrowserFactory
		code    ErrorCode
	}{
		"disabled":   {false, nil, PermissionDenied},
		"no factory": {true, nil, Unsupported},
		"typed nil": {true, func(context.Context, context.Context, BrowserReference) (BrowserWorker, *EngineError) {
			return (*fakeBrowser)(nil), nil
		}, OutcomeUnknown},
	} {
		session, c, err := NewBrowserSession(t.Context(), f.gate, 0, "one", test.enabled, test.factory)
		if err != nil {
			t.Fatal(err)
		}
		_, err = session.Start(t.Context(), c, false)
		if err == nil || err.Code != test.code {
			t.Error(name, err)
		}
	}

	reference := f.start(t, false)
	for _, command := range []string{"", "{"} {
		_, err = f.session.Execute(t.Context(), f.c, reference, jsontext.Value(command))
		wantCode(t, err, InvalidRequest)
	}
	// A failed close keeps the worker, so a fresh start cannot orphan it.
	f.workers[0].closeErr = Rejected(Internal)
	_, err = f.session.Start(t.Context(), f.c, true)
	wantCode(t, err, Internal)
	wantCode(t, f.session.Close(t.Context()), Internal)
	if len(f.workers) != 1 {
		t.Fatal("orphaned a worker")
	}
}
