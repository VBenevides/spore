package server

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

var guardListNames = []string{"bash_allow", "bash_deny", "protected_paths"}

// handlePermissions serves the path lists and the guard lists.
func (s *Server) handlePermissions(id string, command protocol.Command) (bool, error) {
	store := func() *harness.SettingsStore {
		return harness.NewSettingsStore(filepath.Join(s.stateDir(), "settings.json"))
	}
	// lists describes both kinds. A damaged configuration leaves the guard
	// lists out, and an edit then reports the reason.
	lists := func(paths policy.DenyPaths) map[string]any {
		value := map[string]any{
			"deny_read": paths.DenyRead, "deny_write": paths.DenyWrite,
			"allow_exceptions": paths.AllowExceptions, "writable_roots": paths.WritableRoots,
			"conflicts": harness.PathConflicts(paths, os.Getenv("HOME")),
		}
		if revision, rules, err := store().GuardLists(); err == nil {
			value["bash_allow"], value["bash_deny"] = rules.BashAllow, rules.BashDeny
			value["protected_paths"], value["revision"] = rules.ProtectedPaths, revision
		}
		return value
	}
	reply := func(value map[string]any) (bool, error) {
		return true, s.sendResult(id, map[string]any{"permissions": value})
	}
	file := func() string { return filepath.Join(s.stateDir(), policy.DenyFileName) }
	switch c := command.(type) {
	case protocol.PermissionListCommand:
		paths := harness.CurrentDenyPaths(s.stateDir())
		value := lists(paths)
		var notices []string
		for _, list := range []string{harness.ListDenyRead, harness.ListAllowExceptions, harness.ListWritableRoots} {
			if text := harness.PathListWarning(paths, list); text != "" {
				notices = append(notices, text)
			}
		}
		if len(notices) > 0 {
			value["notice"] = strings.Join(notices, "; ")
		}
		value["file"], value["backend"] = file(), s.app.Config().Backend
		return reply(value)
	case protocol.PermissionEditCommand:
		if s.isReadOnly() {
			return true, errors.New("read-only host inspection does not allow permission writes")
		}
		index := -1
		if c.Index != nil {
			index = int(min(*c.Index, 1<<20))
		}
		if slices.Contains(guardListNames, c.List) {
			var selected *int
			if c.Index != nil {
				selected = &index
			}
			if err := store().EditGuardList(c.Revision, c.List, c.Action, selected, c.Value); err != nil {
				return true, err
			}
			s.queueRestartKey("permissions." + c.List)
			value := lists(harness.CurrentDenyPaths(s.stateDir()))
			value["restart_pending"], value["backend"] = true, s.snapshot["sandbox_configured"]
			return reply(value)
		}
		before := harness.CurrentDenyPaths(s.stateDir())
		text := ""
		if c.Value != nil {
			text = *c.Value
		}
		paths, err := harness.EditDenyPaths(s.stateDir(), c.List, c.Action, index, text)
		if err != nil {
			return true, err
		}
		if !paths.Equal(before) {
			s.queueRestartKey("permissions." + c.List)
		}
		value := lists(paths)
		value["file"], value["backend"] = file(), s.snapshot["sandbox_configured"]
		value["restart_pending"] = len(s.restartKeys) > 0
		if notice := harness.PathListWarning(paths, c.List); notice != "" {
			value["notice"] = notice
		}
		return reply(value)
	}
	return false, nil
}
