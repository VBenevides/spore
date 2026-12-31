package harness

import (
	"context"
	"errors"
	"strings"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/sandbox"
)

// computerDelay keeps navigation waits conservative while simple inputs settle
// quickly. An explicit zero is distinct from an omitted wait_ms.
func computerDelay(a computerArguments) int {
	switch a.Action {
	case "screenshot", "windows", "elements":
		return 0
	}
	if a.WaitMS != nil {
		return *a.WaitMS
	}
	switch a.Action {
	case "focus", "type", "move":
		return computerInputMS
	case "key":
		switch strings.ToLower(a.Key) {
		case "ctrl+a", "ctrl+l", "tab", "shift+tab", "esc", "left", "right", "home", "end", "backspace", "delete":
			return computerInputMS
		}
	}
	return computerSettleMS
}

func computerPause(ctx context.Context, delay time.Duration) error {
	if ctx.Err() != nil {
		return sandbox.ErrCancelled
	}
	if delay <= 0 {
		return nil
	}
	timer := time.NewTimer(delay)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return sandbox.ErrCancelled
	case <-timer.C:
		return nil
	}
}

// fillSubmit is one bounded operation on a known single-line field. It does not
// choose another target or continue after navigation without a new screenshot.
func (c *ComputerUse) fillSubmit(ctx context.Context, a computerArguments) (computerFound, error) {
	fail := func(err error) (computerFound, error) { return computerFound{}, err }
	if a.Ref != "" {
		return fail(errors.New("fill_submit needs screenshot coordinates, not ref"))
	}
	if a.Text == "" || len(a.Text) > 4096 || strings.ContainsFunc(a.Text, unicode.IsControl) {
		return fail(errors.New("fill_submit needs 1 to 4096 bytes of single-line text without control characters"))
	}
	point, err := c.point(a.X, a.Y)
	if err != nil {
		return fail(err)
	}
	tree, err := c.tree(ctx)
	if err != nil {
		return fail(err)
	}
	own, err := c.ownProcesses(ctx, tree)
	if err != nil {
		return fail(err)
	}
	target := windowAt(tree, point)
	if target == nil {
		return fail(errors.New("fill_submit needs a point inside a visible application window"))
	}
	if own[target.PID] {
		return fail(errors.New("that point is in the window that runs Spore, which gets no input"))
	}
	if err := c.pointer(ctx, computerArguments{Action: "click", X: a.X, Y: a.Y}); err != nil {
		return fail(err)
	}
	if err := c.pause(ctx, computerInputMS*time.Millisecond); err != nil {
		return fail(err)
	}
	steps := []func() error{
		func() error { return c.pressKey(ctx, "ctrl+a") },
		func() error { return c.typeText(ctx, a.Text) },
		func() error { return c.pressKey(ctx, "enter") },
	}
	for i, step := range steps {
		if err := c.requireFocus(ctx, *target); err != nil {
			return fail(err)
		}
		if err := step(); err != nil {
			return fail(err)
		}
		if i == 1 {
			if err := c.pause(ctx, computerInputMS*time.Millisecond); err != nil {
				return fail(err)
			}
		}
	}
	return computerFound{at: &point}, nil
}

func (c *ComputerUse) requireFocus(ctx context.Context, target swayNode) error {
	if ctx.Err() != nil {
		return sandbox.ErrCancelled
	}
	tree, err := c.tree(ctx)
	if err != nil {
		return err
	}
	focused := focusedWindow(tree)
	if focused == nil || focused.ID != target.ID || focused.PID != target.PID {
		return errors.New("focus changed during fill_submit; stopped before further input; take a fresh screenshot before retrying")
	}
	return nil
}
