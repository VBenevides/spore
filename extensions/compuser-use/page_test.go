package computeruse

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"
	"testing/synctest"
	"time"
	"unicode/utf8"
)

func pageFixture() PageTarget {
	return PageTarget{Browser: BrowserReference{SessionID: "one", BrowserID: "b", Generation: 2}, Scope: "top", Document: "d1"}
}

func TestPageE1OnlyOneMatchCanBeChanged(t *testing.T) {
	for matches, ok := range map[int]bool{-1: false, 0: false, 1: true, 2: false} {
		if (CheckSingleMatch(matches) == nil) != ok {
			t.Error(matches)
		}
	}
}

func TestPageE2E3StaleAndUnselectedTargets(t *testing.T) {
	current := pageFixture()
	if err := CheckPageTarget(current, current); err != nil {
		t.Fatal(err)
	}
	for name, change := range map[string]func(*PageTarget){
		"navigated": func(p *PageTarget) { p.Document = "d0" },
		"frame":     func(p *PageTarget) { p.Scope = "frame-1" },
		"browser":   func(p *PageTarget) { p.Browser.Generation-- },
		"empty":     func(p *PageTarget) { *p = PageTarget{} },
	} {
		requested := current
		change(&requested)
		if err := CheckPageTarget(requested, current); err == nil || err.Code != TargetChanged {
			t.Error(name, err)
		}
	}
	wantCode(t, CheckPageTarget(PageTarget{}, PageTarget{}), TargetChanged)
}

func TestPageE4ValuesStayDistinct(t *testing.T) {
	values := []jsontext.Value{nil, jsontext.Value(`null`), jsontext.Value(`false`), jsontext.Value(`0`), jsontext.Value(`""`)}
	for i, expected := range values {
		for j, actual := range values {
			result, err := Assert(pageFixture(), expected, actual)
			if err != nil || result.Passed != (i == j) || result.Target != pageFixture() {
				t.Error(string(expected), string(actual), result, err)
			}
		}
	}
	absent, _ := Assert(pageFixture(), nil, nil)
	null, _ := Assert(pageFixture(), nil, jsontext.Value(`null`))
	a, errA := json.Marshal(absent)
	n, errN := json.Marshal(null)
	if errA != nil || errN != nil || strings.Contains(string(a), "actual") || !strings.Contains(string(n), `"actual":null`) {
		t.Fatal(string(a), string(n))
	}
	_, err := Assert(pageFixture(), jsontext.Value(`{`), nil)
	wantCode(t, err, InvalidRequest)
}

func TestPageE5WaitRecordsTheOutcome(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		never := func(context.Context) (bool, *EngineError) { return false, nil }
		calls := 0
		third := func(context.Context) (bool, *EngineError) { calls++; return calls == 3, nil }
		cancelled, cancel := context.WithCancel(t.Context())
		cancel()
		for _, test := range []struct {
			ctx       context.Context
			condition func(context.Context) (bool, *EngineError)
			want      WaitOutcome
		}{{t.Context(), third, WaitMet}, {t.Context(), never, WaitExpired}, {cancelled, third, WaitCancelled}} {
			if got, err := Wait(test.ctx, time.Second, test.condition); err != nil || got != test.want {
				t.Error(got, err, test.want)
			}
		}
		_, err := Wait(t.Context(), 0, never)
		wantCode(t, err, InvalidRequest)
		_, err = Wait(t.Context(), time.Second, func(context.Context) (bool, *EngineError) { return false, Rejected(Internal) })
		wantCode(t, err, Internal)
	})
}

func TestPageE7LogsReportTruncation(t *testing.T) {
	exact := strings.Repeat("a", MaxPageLogBytes)
	if got, cut := BoundPageLog(exact); cut || got != exact {
		t.Fatal("exact bound truncated")
	}
	got, cut := BoundPageLog(strings.Repeat("a", MaxPageLogBytes-1) + "é")
	if !cut || len(got) != MaxPageLogBytes-1 || !utf8.ValidString(got) {
		t.Fatal(cut, len(got))
	}
}
