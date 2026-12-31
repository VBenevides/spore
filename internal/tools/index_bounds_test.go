package tools

import (
	"encoding/json/jsontext"
	"math"
	"strconv"
	"testing"
)

func TestIndexFieldsRejectOverflowAndInvalidValues(t *testing.T) {
	for _, raw := range []string{"null", "false", "-1", "18446744073709551615"} {
		args := jmap{"offset": jsontext.Value(raw)}
		if _, err := requireIndexField(args, "offset"); err == nil {
			t.Errorf("required accepted %s", raw)
		}
		if _, err := optionalIndexField(args, "offset", 1); err == nil {
			t.Errorf("optional accepted %s", raw)
		}
	}
	if _, err := requireIndexField(jmap{}, "offset"); err == nil {
		t.Error("required accepted missing value")
	}
	if got, err := optionalIndexField(jmap{}, "offset", 1); err != nil || got != 1 {
		t.Errorf("missing optional: %d %v", got, err)
	}
	for _, want := range []int{0, 1, math.MaxInt} {
		args := jmap{"offset": jsontext.Value(strconv.Itoa(want))}
		if got, err := requireIndexField(args, "offset"); err != nil || got != want {
			t.Errorf("required %d: %d %v", want, got, err)
		}
		if got, err := optionalIndexField(args, "offset", 1); err != nil || got != want {
			t.Errorf("optional %d: %d %v", want, got, err)
		}
	}
}
