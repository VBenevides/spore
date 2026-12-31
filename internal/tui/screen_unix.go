//go:build unix

package tui

import (
	"github.com/gdamore/tcell/v2"
	"github.com/gdamore/tcell/v2/terminfo"
)

// newTerminalScreen uses the standard streams of the process, as the Rust
// client did. A supervisor can give a terminal that is not the controlling one.
func newTerminalScreen() (tcell.Screen, error) {
	tty, err := tcell.NewStdIoTty()
	if err != nil {
		return tcell.NewScreen()
	}
	screen, err := tcell.NewTerminfoScreenFromTty(tty)
	if err == nil {
		return screen, nil
	}
	// TERM=dumb and unknown names still get the ANSI sequences that the
	// previous client always used.
	fallback, lookup := terminfo.LookupTerminfo("xterm")
	if lookup != nil {
		return nil, err
	}
	return tcell.NewTerminfoScreenFromTtyTerminfo(tty, fallback)
}
