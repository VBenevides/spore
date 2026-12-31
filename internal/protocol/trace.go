package protocol

// Opt-in stage timing for benchmarks. It is off unless SPORE_TRACE names a
// file. The client and the server append to the same file. A record holds a
// process ID, a fixed stage name, and times. The API takes no text, so a trace
// cannot hold a prompt or a credential.

import (
	"os"
	"strconv"
	"sync"
	"syscall"
	"time"
)

// TraceStage names one kind of work.
type TraceStage uint8

const (
	// Marks bound the windows that a report measures.
	TraceClientStart TraceStage = iota
	TraceReadyShown
	TracePromptSent
	TraceTurnShown

	TraceStartup
	TraceTurnSetup
	TraceRequestBuild
	TraceContext
	TraceProvider
	TraceToolRun
	TraceJournalSync
	TraceJournalWrite
	TraceProtocol
	TraceTurnFinish
	TraceFramePaint
	TraceFrameWait
)

var traceNames = [...]string{
	"client_start", "ready_shown", "prompt_sent", "turn_shown",
	"startup", "turn_setup", "request_build", "context", "provider_stream", "tool_run",
	"journal_sync", "journal_write", "protocol_transfer", "turn_finish", "frame_paint", "frame_wait",
}

var tracePath = os.Getenv("SPORE_TRACE")

var traceOutput = sync.OnceValue(func() *os.File {
	file, err := os.OpenFile(tracePath, os.O_WRONLY|os.O_APPEND|os.O_CREATE|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil
	}
	return file
})

// Tracing reports whether this process records stage times.
func Tracing() bool { return tracePath != "" }

func traceOff() {}

// Trace starts one span. The returned function ends it.
func Trace(stage TraceStage) func() {
	if tracePath == "" {
		return traceOff
	}
	start := time.Now()
	return func() { traceRecord(stage, start, time.Now()) }
}

// TraceSince records a span that started earlier. A zero start records nothing.
func TraceSince(stage TraceStage, start time.Time) {
	if tracePath != "" && !start.IsZero() {
		traceRecord(stage, start, time.Now())
	}
}

// TraceMark records one moment.
func TraceMark(stage TraceStage) {
	if tracePath != "" {
		now := time.Now()
		traceRecord(stage, now, now)
	}
}

func traceRecord(stage TraceStage, start, end time.Time) {
	file := traceOutput()
	if file == nil || int(stage) >= len(traceNames) {
		return
	}
	line := append(make([]byte, 0, 96), `{"pid":`...)
	line = strconv.AppendInt(line, int64(os.Getpid()), 10)
	line = append(line, `,"stage":"`...)
	line = append(line, traceNames[stage]...)
	line = append(line, `","start":`...)
	line = strconv.AppendInt(line, start.UnixNano(), 10)
	line = append(line, `,"end":`...)
	line = strconv.AppendInt(line, end.UnixNano(), 10)
	// One write per line keeps the lines of two processes whole.
	_, _ = file.Write(append(line, "}\n"...))
}

// TraceExit records the CPU time of this process. A report keeps it apart from
// wall time, because stages of two processes can overlap.
func TraceExit(server bool) {
	if tracePath == "" {
		return
	}
	var usage syscall.Rusage
	file := traceOutput()
	if file == nil || syscall.Getrusage(syscall.RUSAGE_SELF, &usage) != nil {
		return
	}
	name := "client"
	if server {
		name = "server"
	}
	_, _ = file.WriteString(`{"pid":` + strconv.Itoa(os.Getpid()) + `,"process":"` + name +
		`","cpu_ns":` + strconv.FormatInt(usage.Utime.Nano()+usage.Stime.Nano(), 10) + "}\n")
}
