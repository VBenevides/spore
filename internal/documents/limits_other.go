//go:build !linux

package documents

// limitProcess fails closed where the limits are not available.
func limitProcess() error { return ErrWorkerUnavailable }
