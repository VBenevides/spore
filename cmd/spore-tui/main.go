// Command spore-tui starts the terminal client for the Spore AI coding harness.
package main

import (
	"context"
	"fmt"
	"io"
	"os"
	"os/signal"
	"strings"
	"syscall"

	"github.com/VBenevides/spore/internal/tui"
	"golang.org/x/term"
)

func main() {
	if err := run(); err != nil {
		fmt.Fprintf(os.Stderr, "spore-tui: %s\n", tui.Sanitize(err.Error()))
		os.Exit(1)
	}
}

func run() error {
	executable, err := os.Executable()
	if err != nil {
		return err
	}
	stdinTerminal := term.IsTerminal(int(os.Stdin.Fd()))
	options, err := tui.ParseLaunch(os.Args[1:], executable, stdinTerminal)
	if err != nil {
		return err
	}
	var input io.Reader = os.Stdin
	if options.Plain && !options.Help && !options.Version {
		// Keep normal signal termination while waiting for stdin EOF. No child
		// exists yet, and no blocked reader goroutine is left behind. Closing
		// inherited stdin does not reliably unblock its read on all platforms.
		prompt, err := tui.ReadPlainPrompt(input)
		if err != nil {
			return err
		}
		input = strings.NewReader(prompt)
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	defer cancel()
	err = tui.RunClient(ctx, os.Args[1:], executable, stdinTerminal, input, os.Stdout, os.Stderr)
	if ctx.Err() != nil {
		return ctx.Err()
	}
	return err
}
