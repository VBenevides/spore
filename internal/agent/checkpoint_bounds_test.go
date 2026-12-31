package agent

import (
	"encoding/json/jsontext"
	"math"
	"testing"
)

func TestPreservedUsersClampJournalBounds(t *testing.T) {
	records := []jsontext.Value{jsontext.Value(`{"type":"message","role":"user","content":"one"}`)}
	for _, c := range []struct {
		through, activeFrom uint64
		total, want         int
	}{
		{0, 0, 1, 0},
		{0, 2, 1, 1},
		{0, math.MaxUint64, 1, 1},
		{math.MaxUint64, math.MaxUint64, 1, 0},
		{0, math.MaxUint64, 0, 0},
	} {
		if got := ActivePreservedUsers(records, c.through, c.activeFrom, c.total); got != c.want {
			t.Errorf("%+v: got %d", c, got)
		}
	}
}
