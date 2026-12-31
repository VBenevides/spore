package models

import (
	"context"
	"errors"
	"io"
	"net"
	"net/http"
	"time"
)

var (
	errBodyTooLarge = errors.New("body too large")
	errBodyRead     = errors.New("body read failed")
)

// boundedClient is a client for one short request. The transport and its
// connection pool are shared.
func boundedClient(timeout time.Duration, redirect func(*http.Request, []*http.Request) error) *http.Client {
	if redirect == nil {
		redirect = httpClient().CheckRedirect
	}
	return &http.Client{Transport: httpClient().Transport, CheckRedirect: redirect, Timeout: timeout}
}

// getRequest has no default user agent.
func getRequest(ctx context.Context, url string) (*http.Request, error) {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return nil, err
	}
	request.Header.Set("User-Agent", "")
	request.Header.Set("Accept", "application/json")
	return request, nil
}

func requestFailure(ctx context.Context, err error) error {
	if ctx.Err() != nil {
		return ErrCancelled
	}
	message := "connection failed"
	var network net.Error
	if errors.As(err, &network) && network.Timeout() {
		message = "deadline exceeded"
	}
	return &Error{Kind: Transport, Message: message, Err: err}
}

// closeResponse preserves an existing failure and never exposes transport details.
func closeResponse(body io.Closer, result *error, failure error) {
	if err := body.Close(); err != nil && *result == nil {
		*result = failure
	}
}

// readBounded reads a body of at most limit bytes.
func readBounded(ctx context.Context, response *http.Response, limit int) ([]byte, error) {
	if response.ContentLength > int64(limit) {
		return nil, errBodyTooLarge
	}
	body, err := io.ReadAll(io.LimitReader(response.Body, int64(limit)+1))
	switch {
	case ctx.Err() != nil:
		return nil, ErrCancelled
	case err != nil:
		return nil, errBodyRead
	case len(body) > limit:
		return nil, errBodyTooLarge
	}
	return body, nil
}
