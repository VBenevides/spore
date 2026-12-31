package tui

import (
	"context"
	_ "embed"
	"errors"
	"fmt"
	"io"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

//go:embed help.txt
var HelpText string

// RunClient keeps client startup independently testable without changing the
// process environment, PATH, installed binaries or default state directory.
func RunClient(ctx context.Context, args []string, executable string, stdinTerminal bool, input io.Reader, output, diagnostics io.Writer) (outcome error) {
	start := time.Now()
	options, e := ParseLaunch(args, executable, stdinTerminal)
	if e != nil {
		return e
	}
	if options.Version {
		_, e := fmt.Fprintf(output, "spore %s\n", protocol.SporeVersion)
		return e
	}
	if options.Help {
		_, e := io.WriteString(output, HelpText)
		return e
	}
	if !options.Plain && !stdinTerminal {
		return errors.New("the interactive terminal UI needs a terminal; use --plain")
	}
	var connection *Connection
	var events <-chan ServerMessage
	protocol.TraceMark(protocol.TraceClientStart)
	defer protocol.TraceExit(false)
	started := protocol.Trace(protocol.TraceStartup)
	if options.SSH != "" {
		connection, events, e = SpawnSSHConnection(options.SSH, options.RemoteServer, options.Forwarded)
	} else {
		connection, events, e = SpawnConnection(options.Server, options.Forwarded)
	}
	started()
	if e != nil {
		return e
	}
	defer func() {
		shutdown := connection.Close()
		if shutdown != nil {
			if outcome != nil {
				outcome = fmt.Errorf("%v; %w", outcome, shutdown)
			} else {
				outcome = shutdown
			}
		}
	}()
	if !options.Plain {
		return runTerminal(ctx, connection, events, newStartup(start, StateSearchFromEnvironment().Resolve()))
	}
	return RunPlain(ctx, connection, events, input, output, diagnostics)
}
