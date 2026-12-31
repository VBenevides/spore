package sandbox

import (
	"errors"
	"io"
	"os"
	"path/filepath"
	"time"
)

// jobStream copies one output file of a job to its host file.
type jobStream struct {
	source, destination *os.File
	copied              int64
}

func openJobStream(spool, destination string) (*jobStream, error) {
	// The host holds this file before the sandbox starts, so a link that
	// the sandbox puts at the name changes nothing.
	source, err := os.OpenFile(spool, os.O_RDWR|os.O_CREATE|os.O_EXCL, 0o666)
	if err != nil {
		return nil, err
	}
	target, err := os.Create(destination)
	if err != nil {
		return nil, errors.Join(err, source.Close())
	}
	return &jobStream{source: source, destination: target}, nil
}

func (s *jobStream) sync() error {
	count, err := io.Copy(s.destination, io.LimitReader(s.source, streamCeiling-s.copied))
	s.copied += count
	return err
}

type jobCapture struct {
	streams []*jobStream
	spool   string
}

// prepareJobCapture redirects the live files of a managed job to the output
// directory of the sandbox. It returns nil for other operations.
func prepareJobCapture(operation *Operation, output string) (*jobCapture, error) {
	if operation.Kind != OpManagedShell || operation.Live == "" {
		return nil, nil
	}
	if name := filepath.Base(operation.Live); name == "." || name == ".." || name == "/" {
		return nil, denied("job live output has no file name")
	}
	spool, err := os.MkdirTemp(output, "job-capture-")
	if err != nil {
		return nil, err
	}
	capture := &jobCapture{spool: spool}
	for _, name := range []string{"stdout", "stderr"} {
		stream, err := openJobStream(join(spool, "capture."+name), livePath(operation.Live, name))
		if err != nil {
			return nil, errors.Join(err, capture.close())
		}
		capture.streams = append(capture.streams, stream)
	}
	operation.Live = join("/output", filepath.Base(spool)) + "/capture"
	return capture, nil
}

func (c *jobCapture) sync() error {
	var all []error
	for _, stream := range c.streams {
		all = append(all, stream.sync())
	}
	return errors.Join(all...)
}

func (c *jobCapture) close() error {
	var err error
	for _, stream := range c.streams {
		err = errors.Join(err, stream.source.Close(), stream.destination.Close())
	}
	removeOutputTree(c.spool)
	return err
}

// run copies the output while the job runs.
func (c *jobCapture) run(job func() (Output, error)) (Output, error) {
	type result struct {
		output Output
		err    error
	}
	finished := make(chan result, 1)
	go func() {
		output, err := job()
		finished <- result{output, err}
	}()
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
	var copyErr error
	for {
		select {
		case done := <-finished:
			if err := errors.Join(copyErr, c.sync()); err != nil {
				return Output{}, err
			}
			return done.output, done.err
		case <-ticker.C:
			// The job continues; the error returns after it ends.
			copyErr = errors.Join(copyErr, c.sync())
		}
	}
}
