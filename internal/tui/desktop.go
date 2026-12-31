package tui

import (
	"context"
	"errors"
	"net/url"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"
)

const (
	authorizationURLBytes = 4096
	clipboardValueBytes   = 65536
	browserTimeout        = 5 * time.Second
	clipboardTimeout      = 2 * time.Second
)

var errAuthorizationURL = errors.New("invalid authorization URL")

// validAuthorizationURL allows only the explicit authorization pages to reach
// a browser: HTTPS, no user, port or fragment, and an exact host and path.
func validAuthorizationURL(value string) error {
	controlOrSpace := func(c rune) bool { return unicode.IsControl(c) || unicode.IsSpace(c) }
	rest, secure := strings.CutPrefix(value, "https://")
	if !secure || len(value) > authorizationURLBytes || strings.ContainsFunc(value, controlOrSpace) || strings.Contains(value, "#") {
		return errAuthorizationURL
	}
	// An encoded control byte must not reach the program that opens the URL.
	for i := 0; i+2 < len(value); i++ {
		if value[i] == '%' {
			if b, err := strconv.ParseUint(value[i+1:i+3], 16, 8); err == nil && (b < 0x20 || b == 0x7f) {
				return errAuthorizationURL
			}
		}
	}
	authority := rest
	if end := strings.IndexAny(rest, "/?"); end >= 0 {
		authority = rest[:end]
	}
	if authority == "" || strings.ContainsAny(authority, "@:") {
		return errAuthorizationURL
	}
	path, _, query := strings.Cut(rest[len(authority):], "?")
	allowed := false
	switch strings.ToLower(authority) {
	case "opencode.ai":
		allowed = path == "/console/device" || path == "/console/device/"
	case "commandcode.ai":
		allowed = !query && (path == "/studio" || path == "/studio/")
	case "auth.openai.com", "claude.ai":
		allowed = query && path == "/oauth/authorize"
	}
	if _, err := url.Parse(value); err != nil || !allowed {
		return errAuthorizationURL
	}
	return nil
}

// desktopEnvironment has the display settings that desktop helpers need. It
// never has provider secrets or shell startup hooks.
func desktopEnvironment() []string {
	keys := []string{"DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "XAUTHORITY",
		"HOME", "PATH", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "XDG_SESSION_TYPE",
		"XDG_CURRENT_DESKTOP", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"}
	return slices.DeleteFunc(os.Environ(), func(entry string) bool {
		name, _, _ := strings.Cut(entry, "=")
		return !slices.Contains(keys, name)
	})
}

// runDesktop runs one desktop program with input on its standard input.
func runDesktop(ctx context.Context, input string, name string, args ...string) error {
	command := exec.CommandContext(ctx, name, args...)
	command.Env = desktopEnvironment()
	if name == "tmux" {
		// Keep only the socket identity of the terminal multiplexer.
		command.Env = append(command.Env, "TMUX="+os.Getenv("TMUX"))
	}
	if input != "" {
		command.Stdin = strings.NewReader(input)
	}
	// Clipboard owners stay alive, so do not wait for their open pipes.
	command.WaitDelay = time.Second
	return command.Run()
}

type desktopRunner func(ctx context.Context, input string, name string, args ...string) error

// openURL opens an authorization page in the browser. The desktop work runs
// outside the UI loop, and the result returns to it.
func (a *app) openURL(value string) {
	if err := validAuthorizationURL(value); err != nil {
		a.noteError(err)
		return
	}
	program := "xdg-open"
	if runtime.GOOS == "darwin" {
		program = "open"
	}
	run := a.desktop
	a.later(func() func() {
		ctx, cancel := context.WithTimeout(context.Background(), browserTimeout)
		defer cancel()
		if run(ctx, "", program, value) != nil {
			return func() { a.note("Browser launcher failed; open the displayed URL manually.") }
		}
		return func() {}
	})
}

// copyValue copies a short value. It asks the terminal when no desktop
// clipboard program takes the value.
func (a *app) copyValue(value, done string) {
	if value == "" || len(value) > clipboardValueBytes || strings.ContainsFunc(value, unicode.IsControl) {
		a.note("Invalid clipboard text.")
		return
	}
	run := a.desktop
	programs := [][]string{{"wl-copy"}, {"xclip", "-selection", "clipboard"}, {"xsel", "--clipboard", "--input"}}
	if runtime.GOOS == "darwin" {
		programs = [][]string{{"pbcopy"}}
	}
	a.later(func() func() {
		ctx, cancel := context.WithTimeout(context.Background(), clipboardTimeout)
		defer cancel()
		for _, program := range programs {
			if run(ctx, value, program[0], program[1:]...) == nil {
				return func() { a.note(done) }
			}
		}
		return func() {
			a.canvas.Screen.SetClipboard([]byte(value))
			a.note(done + " The terminal received the copy request.")
		}
	})
}

// later runs work off the UI loop and applies its result on the loop. Without
// a loop, as in tests, it runs both at once.
func (a *app) later(work func() func()) {
	if a.posted == nil {
		work()()
		return
	}
	posted := a.posted
	go func() {
		// A panic here would end the process before the terminal is restored.
		defer func() {
			if recover() != nil {
				posted <- func() { a.note("A background task failed.") }
			}
		}()
		posted <- work()
	}()
}
