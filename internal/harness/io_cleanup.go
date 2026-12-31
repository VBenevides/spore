package harness

import (
	"io"
	"os"
)

// closeAfter always releases the resource. Keep an existing operation error
// unchanged for callers that rely on its type or cross-language error text;
// otherwise report a close failure using the usual I/O error representation.
func closeAfter(resource io.Closer, primary error) error {
	closeErr := resource.Close()
	if primary != nil {
		return primary
	}
	return rustIOError(closeErr)
}

// discardReplacement releases an unpublished journal replacement without
// flushing buffered content that is about to be discarded.
func discardReplacement(path string, file *os.File, primary error) error {
	failure := closeAfter(file, primary)
	if err := os.Remove(path); err != nil && !os.IsNotExist(err) && failure == nil {
		failure = rustIOError(err)
	}
	return failure
}
