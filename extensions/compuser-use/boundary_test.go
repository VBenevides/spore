package computeruse

import (
	"fmt"
	"math"
	"strings"
	"testing"
	"time"
)

func TestGoArgumentsCannotBypassValidation(t *testing.T) {
	now := time.Now()
	for _, x := range []float64{math.NaN(), math.Inf(1), math.Inf(-1), -1} {
		action, e := NewAction(Move{Type: "move", Point: Point{FrameID: "frame_fixture", XPX: x}})
		if e != nil {
			continue
		}
		request, failure := NewRequest(ToolExecute, ExecuteRequest{RequestID: "req_fixture", SessionID: "ses_fixture", ObservationID: "obs_fixture", Target: WindowTarget{WindowID: "win_fixture"}, Delivery: Foreground, Actions: []Action{action}, DeadlineMS: 5000})
		if failure != nil {
			continue
		}
		c := new(counter)
		if _, e := Invoke(c, request, "1.0", now, now); e == nil || c.calls != 0 {
			t.Fatal(x, e, c.calls)
		}
	}
	r, e := Parse(ToolExecute, []byte(executeFixture(`{"type":"type_text","text":"SECRET_TYPED_PAYLOAD","require_focus":true}`)))
	if e != nil {
		t.Fatal(e)
	}
	call, e := Validate(r, "1.0", now, now)
	if e != nil {
		t.Fatal(e)
	}
	for _, format := range []string{"%v", "%+v", "%#v"} {
		if strings.Contains(fmt.Sprintf(format, call), "SECRET") {
			t.Fatal("validated debug output exposed a payload")
		}
	}
	if _, e := Validate(r, "1.0", now, now.Add(-time.Nanosecond)); e == nil || e.Code != Timeout {
		t.Fatal(e)
	}
}
func TestApprovalExpiryLimitsAndRequestIDPropagation(t *testing.T) {
	now := time.Now()
	call := policyCall(t, fixtureActions()[0], now)
	g, c := writable(t)
	target := evidence()
	for _, expiry := range []time.Time{now, now.Add(-time.Second), now.Add(31 * time.Second), call.Deadline().Add(time.Nanosecond)} {
		if g.Approve(c, call, target, now, expiry) == nil {
			t.Fatal("invalid expiry")
		}
	}
	if e := g.Approve(c, call, target, now, now.Add(time.Second)); e != nil {
		t.Fatal(e)
	}
	_, e := g.Execute(call, target, now, func() (any, *EngineError) { return nil, Rejected(Internal) })
	if e == nil || e.RequestID == nil || *e.RequestID != "req_fixture" {
		t.Fatal(e)
	}
	if e := g.Approve(c, call, target, now, now.Add(time.Second)); e != nil {
		t.Fatal(e)
	}
	_, e = g.Execute(call, target, call.Deadline(), func() (any, *EngineError) { t.Fatal("expired call dispatched"); return nil, nil })
	if e == nil || e.Code != Timeout {
		t.Fatal(e)
	}
}
