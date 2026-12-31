package documents

// The process boundary of the parsers.

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"io"
	"os"
	"os/exec"
	"runtime/debug"
	"slices"
	"strconv"
	"time"
)

const (
	// JSON can expand control characters. This bounds transport, not preview.
	maxResponse = 512 << 10
	// memoryBytes bounds eager readers and malformed parser allocations.
	memoryBytes = 1 << 30
)

// response is the reply of a worker, in the form of the Rust release.
type response struct {
	Result outcome `json:"result"`
	// Extraction is present when the host asked and it is small enough.
	Extraction *extraction `json:"extraction,omitzero"`
}

type outcome struct {
	Ok  *Output `json:"Ok,omitzero"`
	Err Error   `json:"Err,omitzero"`
}

func failure(err Error) response { return response{Result: outcome{Err: err}} }

type extraction struct {
	Format Format `json:"format"`
	Lines  Lines  `json:"lines"`
}

var workers = make(chan struct{}, MaxWorkers)

// Acquire admits one worker. Call release after the worker stops.
func Acquire(ctx context.Context) (release func(), err error) {
	if ctx.Err() != nil {
		return nil, ErrCancelled
	}
	select {
	case workers <- struct{}{}:
		return func() { <-workers }, nil
	case <-ctx.Done():
		return nil, ErrCancelled
	}
}

// Request is one window of a document.
type Request struct {
	Data          []byte
	Path          string // Only a name hint.
	Offset, Limit int
}

// Command builds the worker process. The caller wraps it in the selected
// execution backend. There is no host fallback.
type Command func(ctx context.Context, arguments []string) (*exec.Cmd, error)

// Run parses a document in a worker process.
func Run(ctx context.Context, command Command, request Request) (Output, error) {
	output, _, err := run(ctx, command, request, WorkerSeconds*time.Second, false)
	return output, err
}

type limited struct {
	buffer bytes.Buffer
	limit  int
	over   func()
}

func (l *limited) Write(p []byte) (int, error) {
	if l.buffer.Len()+len(p) > l.limit {
		l.over()
		return 0, ErrOutputBudget
	}
	return l.buffer.Write(p)
}

func run(ctx context.Context, command Command, request Request, deadline time.Duration, extract bool) (output Output, entry *extraction, failure error) {
	var none Output
	if err := CheckInputSize(int64(len(request.Data))); err != nil {
		return none, nil, err
	}
	if ctx.Err() != nil {
		return none, nil, ErrCancelled
	}
	scratch, err := os.MkdirTemp("", "spore-document-")
	if err != nil {
		return none, nil, ErrWorkerUnavailable
	}
	defer func() {
		if err := os.RemoveAll(scratch); err != nil && failure == nil {
			output, entry, failure = none, nil, ErrWorkerFailed
		}
	}()
	arguments := []string{"--document-worker", request.Path, strconv.Itoa(request.Offset), strconv.Itoa(request.Limit)}
	stdout := &limited{limit: maxResponse}
	if extract {
		arguments = append(arguments, "--emit-extraction")
		stdout.limit += maxEntryBytes
	}
	bounded, stop := context.WithTimeout(ctx, deadline)
	defer stop()
	overflow := false
	stdout.over = func() { overflow = true; stop() }
	cmd, err := command(bounded, arguments)
	if err != nil {
		return none, nil, ErrWorkerUnavailable
	}
	cmd.Env, cmd.Dir = []string{}, scratch
	cmd.Stdin, cmd.Stdout = bytes.NewReader(request.Data), stdout
	cmd.WaitDelay = time.Second
	if err := cmd.Start(); err != nil {
		return none, nil, ErrWorkerUnavailable
	}
	err = cmd.Wait()
	switch {
	case ctx.Err() != nil:
		return none, nil, ErrCancelled
	case overflow:
		return none, nil, ErrOutputBudget
	case bounded.Err() != nil:
		return none, nil, ErrDeadline
	case err != nil:
		return none, nil, ErrWorkerFailed
	}
	var reply response
	if json.Unmarshal(stdout.buffer.Bytes(), &reply) != nil {
		return none, nil, ErrWorkerFailed
	}
	if _, named := errorText[reply.Result.Err]; named {
		return none, nil, reply.Result.Err
	}
	if reply.Result.Ok == nil || reply.Result.Err != "" {
		return none, nil, ErrWorkerFailed
	}
	return *reply.Result.Ok, reply.Extraction, nil
}

var extractors = map[Format]func([]byte) (*Lines, error){PDF: extractPDF, DOCX: extractDocx, XLSX: extractXLSX, XLSB: extractXLSB, XLS: extractXLS, ODS: extractODS}

// extract returns the text of a document and the name mismatch warning.
func extract(data []byte, path string) (*extraction, error) {
	format, err := Detect(data)
	if err != nil {
		return nil, err
	}
	parse, ok := extractors[format]
	if !ok {
		return nil, ErrParserUnavailable
	}
	lines, err := parse(data)
	if err != nil {
		return nil, err
	}
	if !slices.Contains(formatExtensions[format], extension(path)) {
		lines.Rows = slices.Insert(lines.Rows, 0, "Warning: detected document bytes disagree with the filename extension.")
	}
	return &extraction{format, *lines}, nil
}

func work(arguments []string, input io.Reader) (reply response) {
	defer func() {
		// A panic text can hold document content.
		if recover() != nil {
			reply = failure(ErrWorkerFailed)
		}
	}()
	fail := func(err error) response {
		named, ok := err.(Error)
		if !ok {
			named = ErrWorkerFailed
		}
		return failure(named)
	}
	data, err := io.ReadAll(io.LimitReader(input, MaxInputBytes+1))
	if err != nil {
		return fail(err)
	}
	if err := CheckInputSize(int64(len(data))); err != nil {
		return fail(err)
	}
	if len(arguments) < 4 {
		return fail(ErrInvalidRange)
	}
	offset, offsetErr := strconv.Atoi(arguments[2])
	limit, limitErr := strconv.Atoi(arguments[3])
	if offsetErr != nil || limitErr != nil {
		return fail(ErrInvalidRange)
	}
	result, err := extract(data, arguments[1])
	if err != nil {
		return fail(err)
	}
	output, err := render(result.Format, data, &result.Lines, offset, limit)
	if err != nil {
		return fail(err)
	}
	reply = response{Result: outcome{Ok: &output}}
	if len(arguments) > 4 && arguments[4] == "--emit-extraction" {
		if encoded, err := json.Marshal(result, json.Deterministic(true)); err == nil && len(encoded) <= maxEntryBytes {
			reply.Extraction = result
		}
	}
	return reply
}

// Main is the worker entry. Call it before any credential or host setup.
// arguments start with "--document-worker".
func Main(arguments []string) int {
	// Never print parser errors or panic values. The parent reads stdout only.
	debug.SetTraceback("none")
	if err := limitProcess(); err != nil {
		return 1
	}
	encoded, err := json.Marshal(work(arguments, os.Stdin), json.Deterministic(true))
	if err != nil {
		return 1
	}
	if _, err := os.Stdout.Write(encoded); err != nil {
		return 1
	}
	return 0
}
