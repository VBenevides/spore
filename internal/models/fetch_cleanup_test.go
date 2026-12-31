package models

import (
	"errors"
	"strings"
	"testing"
)

type responseCloser struct {
	err    error
	closed bool
}

func (c *responseCloser) Close() error {
	c.closed = true
	return c.err
}

func TestCloseResponsePreservesFailuresAndRedactsDetails(t *testing.T) {
	primary := errors.New("primary request failure")
	private := errors.New("sensitive transport detail")
	failure := ProviderError("response transport failed")
	for _, test := range []struct {
		name     string
		primary  error
		closeErr error
		want     error
	}{
		{"success", nil, nil, nil},
		{"close failure", nil, private, failure},
		{"primary failure", primary, nil, primary},
		{"both failures", primary, private, primary},
	} {
		t.Run(test.name, func(t *testing.T) {
			body := &responseCloser{err: test.closeErr}
			result := test.primary
			closeResponse(body, &result, failure)
			if !body.closed || !errors.Is(result, test.want) {
				t.Fatal(body.closed, result)
			}
			if result != nil && strings.Contains(result.Error(), private.Error()) {
				t.Fatal("transport detail was exposed")
			}
		})
	}
}
