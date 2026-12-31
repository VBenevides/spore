package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"sync/atomic"
	"testing"
	"time"
)

func stageFixture(t *testing.T) (*StageGate, *StageController) {
	t.Helper()
	g, c, err := NewStageGate()
	if err != nil {
		t.Fatal(err)
	}
	return g, c
}

func TestStageE1CodeOnlyDeniesLiveEffects(t *testing.T) {
	g, _ := stageFixture(t)
	for _, effect := range []Effect{HeadlessBrowserEffect, HeadedBrowserEffect, DesktopObservationEffect, DesktopInputEffect, GUIFileOpenEffect} {
		t.Run(string(rune('0'+effect)), func(t *testing.T) {
			calls := 0
			_, err := g.Run(t.Context(), effect, func(context.Context) (jsontext.Value, *EngineError) {
				calls++
				return jsontext.Value(`true`), nil
			})
			if err == nil || err.Code != PermissionDenied || err.Dispatched != NotDispatched || calls != 0 {
				t.Fatal("live effect crossed code-only gate", err, calls)
			}
		})
	}
	for _, raw := range []string{
		`{"operation":"open","mode":"desktop","requested_access":"read_write","approved":true}`,
		`{"operation":"open","mode":"desktop","requested_access":"read_only","command":"xdg-open fixture.txt"}`,
	} {
		c := new(counter)
		wrapped, err := g.Wrap(t.Context(), c)
		if err != nil {
			t.Fatal(err)
		}
		now := time.Now()
		_, err = InvokeJSON(wrapped, ToolSession, []byte(raw), SchemaVersion, now, now)
		if err == nil || c.calls != 0 {
			t.Fatal("forged request dispatched", err, c.calls)
		}
	}
}

func TestStageValidatedBoundaryDeniesOpenObserveAndInput(t *testing.T) {
	g, _ := stageFixture(t)
	fixtures := requestFixtures()
	fixtures[ToolExecute] = []string{executeFixture(fixtureActions()[0])}
	for tool, requests := range fixtures {
		for _, raw := range requests {
			c := new(counter)
			wrapped, err := g.Wrap(t.Context(), c)
			if err != nil {
				t.Fatal(err)
			}
			now := time.Now()
			_, err = InvokeJSON(wrapped, tool, []byte(raw), SchemaVersion, now, now)
			var head struct {
				Operation string `json:"operation"`
			}
			_ = json.Unmarshal([]byte(raw), &head)
			metadata := tool == ToolSession && head.Operation != "open"
			if metadata {
				if err != nil || c.calls != 1 {
					t.Fatal("logical metadata refused", err, c.calls)
				}
			} else if err == nil || err.Code != PermissionDenied || c.calls != 0 {
				t.Fatal("desktop request dispatched", err, c.calls)
			}
		}
	}
}

func TestStageE3UnavailableCallbackDoesNotFallback(t *testing.T) {
	g, c := stageFixture(t)
	if err := g.SetStage(c, BrowserFixtures); err != nil {
		t.Fatal(err)
	}
	calls := 0
	_, err := g.Run(t.Context(), HeadlessBrowserEffect, func(context.Context) (jsontext.Value, *EngineError) {
		calls++
		return nil, Rejected(Unsupported)
	})
	if err == nil || err.Code != Unsupported || calls != 1 {
		t.Fatal(err, calls)
	}
	if err := g.SetStage(c, CodeOnly); err != nil {
		t.Fatal(err)
	}
	_, err = g.Run(t.Context(), HeadlessBrowserEffect, func(context.Context) (jsontext.Value, *EngineError) {
		t.Fatal("revoked callback dispatched")
		return nil, nil
	})
	if err == nil || err.Code != PermissionDenied {
		t.Fatal(err)
	}
}

func TestStageE4UntrustedStateCannotGrantPolicy(t *testing.T) {
	g, _ := stageFixture(t)
	_, foreign := stageFixture(t)
	for _, c := range []*StageController{nil, {}, foreign} {
		if err := g.SetStage(c, BrowserFixtures); err == nil || err.Code != PermissionDenied {
			t.Fatal("foreign authority accepted", err)
		}
	}
	for _, raw := range []string{`{}`, `{"stage":1}`, `{"approved":true,"profile":"fixture"}`, `null`} {
		if err := json.Unmarshal([]byte(raw), g); err == nil {
			t.Fatal("saved state changed host gate")
		}
	}
	_, err := g.Run(t.Context(), HeadlessBrowserEffect, func(context.Context) (jsontext.Value, *EngineError) {
		t.Fatal("untrusted state granted dispatch")
		return nil, nil
	})
	if err == nil || err.Code != PermissionDenied {
		t.Fatal(err)
	}
}

func TestStageE6PendingRequestChecksCurrentPolicy(t *testing.T) {
	g, c := stageFixture(t)
	if err := g.SetStage(c, BrowserFixtures); err != nil {
		t.Fatal(err)
	}
	ready, release := make(chan struct{}), make(chan struct{})
	done := make(chan *EngineError, 1)
	var calls atomic.Int32
	go func() {
		close(ready)
		<-release
		_, err := g.Run(t.Context(), HeadlessBrowserEffect, func(context.Context) (jsontext.Value, *EngineError) {
			calls.Add(1)
			return jsontext.Value(`true`), nil
		})
		done <- err
	}()
	<-ready
	if err := g.SetStage(c, CodeOnly); err != nil {
		t.Fatal(err)
	}
	close(release)
	if err := <-done; err == nil || err.Code != PermissionDenied || calls.Load() != 0 {
		t.Fatal(err, calls.Load())
	}
}

func TestStageE7BrowserPermissionNeverGrantsDesktop(t *testing.T) {
	g, c := stageFixture(t)
	if err := g.SetStage(c, BrowserFixtures); err != nil {
		t.Fatal(err)
	}
	for _, effect := range []Effect{MetadataEffect, HeadlessBrowserEffect, HeadedBrowserEffect, DesktopObservationEffect, DesktopInputEffect, GUIFileOpenEffect} {
		calls := 0
		_, err := g.Run(t.Context(), effect, func(context.Context) (jsontext.Value, *EngineError) {
			calls++
			return jsontext.Value(`true`), nil
		})
		allowed := effect == MetadataEffect || effect == HeadlessBrowserEffect
		if allowed && (err != nil || calls != 1) || !allowed && (err == nil || calls != 0) {
			t.Fatal(effect, err, calls)
		}
	}
}

func TestStageE8StopAndRevocationCancelWithoutWaiting(t *testing.T) {
	for _, stop := range []bool{false, true} {
		g, c := stageFixture(t)
		if err := g.SetStage(c, BrowserFixtures); err != nil {
			t.Fatal(err)
		}
		ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
		defer cancel()
		started := make(chan struct{})
		done := make(chan *EngineError, 1)
		go func() {
			_, err := g.Run(ctx, HeadlessBrowserEffect, func(active context.Context) (jsontext.Value, *EngineError) {
				close(started)
				<-active.Done()
				return jsontext.Value(`true`), nil
			})
			done <- err
		}()
		<-started
		var err *EngineError
		if stop {
			err = g.Close(c)
			if again := g.Close(c); again != nil {
				t.Fatal(again)
			}
		} else {
			err = g.SetStage(c, CodeOnly)
		}
		if err != nil {
			t.Fatal(err)
		}
		select {
		case err := <-done:
			if err == nil || err.Code != Cancelled || err.Dispatched != DispatchUnknown {
				t.Fatal("cancelled callback reported success", err)
			}
		case <-ctx.Done():
			t.Fatal("stop waited for the active callback")
		}
		if len(g.active) != 0 {
			t.Fatal("callback tracking leaked")
		}
		if stop && g.SetStage(c, BrowserFixtures) == nil {
			t.Fatal("closed gate reopened")
		}
	}
}

func TestStageZeroInvalidAndCancelledInputs(t *testing.T) {
	g, c := stageFixture(t)
	callback := func(context.Context) (jsontext.Value, *EngineError) { return jsontext.Value(`true`), nil }
	var zero StageGate
	if _, err := zero.Run(t.Context(), MetadataEffect, callback); err == nil {
		t.Fatal("zero gate granted access")
	}
	for _, effect := range []Effect{0, 255} {
		if _, err := g.Run(t.Context(), effect, callback); err == nil || err.Code != InvalidRequest {
			t.Fatal(err)
		}
	}
	if g.SetStage(c, ExecutionStage(255)) == nil || g.Close(nil) == nil {
		t.Fatal("invalid host request accepted")
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	for _, test := range []struct {
		name     string
		ctx      context.Context
		callback func(context.Context) (jsontext.Value, *EngineError)
		code     ErrorCode
	}{
		{name: "nil context", callback: callback, code: InvalidRequest},
		{name: "nil callback", ctx: t.Context(), code: InvalidRequest},
		{name: "cancelled context", ctx: ctx, callback: callback, code: Cancelled},
	} {
		t.Run(test.name, func(t *testing.T) {
			if _, err := g.Run(test.ctx, MetadataEffect, test.callback); err == nil || err.Code != test.code || err.Dispatched != NotDispatched {
				t.Fatal("invalid run accepted", err)
			}
		})
	}
	if _, err := g.Wrap(t.Context(), nil); err == nil {
		t.Fatal("nil backend accepted")
	}
	b, _ := g.Wrap(t.Context(), new(counter))
	if _, err := b.Call(nil); err == nil {
		t.Fatal("nil validated call accepted")
	}
}
