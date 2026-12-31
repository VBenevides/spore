//go:build !unix

package tui

import "github.com/gdamore/tcell/v2"

func newTerminalScreen() (tcell.Screen, error) { return tcell.NewScreen() }
