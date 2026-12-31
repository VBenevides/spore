package computeruse

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"errors"
	"time"
	"unicode/utf8"
)

const MaxPageLogBytes = 64 << 10

// PageTarget names the document an observation came from. Scope selects the top
// document, one frame, one popup, or one shadow root. Document changes on every
// navigation or replacement.
type PageTarget struct {
	Browser  BrowserReference `json:"browser"`
	Scope    string           `json:"scope"`
	Document string           `json:"document"`
}

// CheckPageTarget refuses stale references and unselected scopes.
func CheckPageTarget(requested, current PageTarget) *EngineError {
	if !validID(requested.Scope) || !validID(requested.Document) || requested != current {
		return Rejected(TargetChanged)
	}
	return nil
}

// CheckSingleMatch guards a mutation. It never picks one of several elements.
func CheckSingleMatch(matches int) *EngineError {
	if matches != 1 {
		return Rejected(TargetChanged)
	}
	return nil
}

type AssertionResult struct {
	Target PageTarget `json:"target"`
	Passed bool       `json:"passed"`
	// Actual is omitted when the page had no value. A null value stays "null".
	Actual jsontext.Value `json:"actual,omitzero"`
}

// Assert compares canonical JSON. A nil value means that the field is absent,
// which differs from null, false, zero, and the empty string.
func Assert(target PageTarget, expected, actual jsontext.Value) (AssertionResult, *EngineError) {
	result := AssertionResult{Target: target}
	want, err := canonical(expected)
	if err != nil {
		return result, err
	}
	got, err := canonical(actual)
	if err != nil {
		return result, err
	}
	result.Actual = actual.Clone()
	result.Passed = (expected == nil) == (actual == nil) && bytes.Equal(want, got)
	return result, nil
}

func canonical(value jsontext.Value) (jsontext.Value, *EngineError) {
	if value == nil {
		return nil, nil
	}
	clone := value.Clone()
	if len(clone) > MaxBrowserSessionReplyBytes || clone.Canonicalize() != nil {
		return nil, Rejected(InvalidRequest)
	}
	return clone, nil
}

type WaitOutcome string

const (
	WaitMet       WaitOutcome = "met"
	WaitExpired   WaitOutcome = "expired"
	WaitCancelled WaitOutcome = "cancelled"
)

// Wait records what happened. The condition must honor its context.
func Wait(ctx context.Context, limit time.Duration, condition func(context.Context) (bool, *EngineError)) (WaitOutcome, *EngineError) {
	if ctx == nil || condition == nil || limit <= 0 || limit > time.Minute {
		return "", Rejected(InvalidRequest)
	}
	bounded, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	tick := time.NewTicker(10 * time.Millisecond)
	defer tick.Stop()
	for {
		if bounded.Err() == nil {
			met, err := condition(bounded)
			if err != nil && bounded.Err() == nil {
				return "", err
			}
			if met && bounded.Err() == nil {
				return WaitMet, nil
			}
		}
		select {
		case <-bounded.Done():
			if errors.Is(ctx.Err(), context.Canceled) {
				return WaitCancelled, nil
			}
			return WaitExpired, nil
		case <-tick.C:
		}
	}
}

// BoundPageLog keeps a valid UTF-8 prefix and reports truncation.
func BoundPageLog(text string) (string, bool) {
	if len(text) <= MaxPageLogBytes {
		return text, false
	}
	end := MaxPageLogBytes
	for end > 0 && !utf8.RuneStart(text[end]) {
		end--
	}
	return text[:end], true
}
