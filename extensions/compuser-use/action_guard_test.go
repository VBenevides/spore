package computeruse

import (
	"math"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
)

func TestActionE3FrameCoordinates(t *testing.T) {
	for _, test := range []struct {
		x, y float64
		ok   bool
	}{
		{0, 0, true}, {99.5, 49.5, true}, {100, 0, false}, {0, 50, false},
		{-1, 0, false}, {math.NaN(), 0, false}, {0, math.Inf(1), false},
	} {
		if err := CheckFramePoint(Point{FrameID: "f1", XPX: test.x, YPX: test.y}, "f1", 100, 50); (err == nil) != test.ok {
			t.Error(test, err)
		}
	}
	wantCode(t, CheckFramePoint(Point{FrameID: "f0"}, "f1", 100, 50), StaleFrame)
	wantCode(t, CheckFramePoint(Point{FrameID: "f1"}, "f1", 0, 0), InvalidRequest)
}

func TestActionE4TextStaysExactOrIsRefused(t *testing.T) {
	for _, text := range []string{"", "é日本", "one\ntwo", strings.Repeat("a", MaxTextBytes)} {
		if !validText(text) {
			t.Error("refused", len(text))
		}
	}
	if validText(strings.Repeat("a", MaxTextBytes+1)) {
		t.Error("accepted oversized text")
	}
}

func TestActionE6OneDispatchPerRequest(t *testing.T) {
	guard := new(ActionGuard)
	var wins atomic.Int32
	var group sync.WaitGroup
	for range 8 {
		group.Go(func() {
			if guard.Claim("r1", "f1", "f1") == nil {
				wins.Add(1)
			}
		})
	}
	group.Wait()
	if wins.Load() != 1 {
		t.Fatal(wins.Load())
	}
	wantCode(t, guard.Claim("r2", "f1", "f2"), StaleFrame)
	wantCode(t, guard.Claim("r2", "", ""), StaleFrame)
	wantCode(t, guard.Claim("", "f1", "f1"), InvalidRequest)
	for i := 1; i < MaxActionClaims; i++ {
		if err := guard.Claim("n"+strconv.Itoa(i), "f1", "f1"); err != nil {
			t.Fatal(i, err)
		}
	}
	wantCode(t, guard.Claim("over", "f1", "f1"), Internal)
	wantCode(t, guard.Claim("r1", "f1", "f1"), InvalidRequest)
}
