package policy

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"slices"
	"strings"
	"syscall"
)

// PlanDirectory is the only directory that plan mode can write.
const PlanDirectory = ".agent-work"

var (
	// ErrDenied wraps each refusal of an execution request.
	ErrDenied = errors.New("execution denied")
	// ErrCancelled reports a cancelled request.
	ErrCancelled = errors.New("operation cancelled")
)

func inPlanDirectory(roots []string, path string) bool {
	if len(roots) == 0 {
		return false
	}
	relative := path
	if strings.HasPrefix(path, "/") {
		at := slices.IndexFunc(roots, func(root string) bool { return hasPathPrefix(path, root) })
		if at < 0 {
			return false
		}
		relative, _ = stripPathPrefix(path, roots[at])
	}
	var parts []string
	for _, part := range components(relative) {
		switch part {
		case ".":
		case "..", "/":
			return false
		default:
			parts = append(parts, part)
		}
	}
	if len(parts) < 2 || parts[0] != PlanDirectory {
		return false
	}
	current := roots[0]
	for _, part := range parts {
		current = joinPath(current, part)
		info, err := os.Lstat(current)
		switch {
		case errors.Is(err, fs.ErrNotExist):
			return true
		case err != nil, info.Mode()&fs.ModeSymlink != 0:
			return false
		}
		// A second hard link can lead out of the directory.
		if s, ok := info.Sys().(*syscall.Stat_t); info.Mode().IsRegular() && (!ok || s.Nlink > 1) {
			return false
		}
	}
	return true
}

// ToolPolicy says which tools a session can use.
type ToolPolicy struct {
	mode       Mode
	enabled    map[string]bool
	permission PermissionMode // empty when there is no preset
	guard      *Guard
	profile    *Profile
	planRoots  []string
}

// NewToolPolicy enables the named tools.
func NewToolPolicy(mode Mode, enabled ...string) ToolPolicy {
	set := make(map[string]bool, len(enabled))
	for _, name := range enabled {
		set[name] = true
	}
	return ToolPolicy{mode: mode, enabled: set}
}

// Mode is the session mode.
func (p ToolPolicy) Mode() Mode { return p.mode }

// WithMode returns a copy with another mode.
func (p ToolPolicy) WithMode(mode Mode) ToolPolicy { p.mode = mode; return p }

// WithPlanRoots sets the workspaces that can hold the plan directory.
func (p ToolPolicy) WithPlanRoots(roots ...string) ToolPolicy {
	p.planRoots = slices.Clone(roots)
	return p
}

// WithGuard adds a preset and a guard.
func (p ToolPolicy) WithGuard(mode PermissionMode, guard *Guard) ToolPolicy {
	p.permission, p.guard = mode, guard
	return p
}

// WithProfile records each guard answer.
func (p ToolPolicy) WithProfile(profile *Profile) ToolPolicy { p.profile = profile; return p }

// PlanWrites reports that plan mode can write the plan directory.
func (p ToolPolicy) PlanWrites() bool { return len(p.planRoots) > 0 }

// Enabled reports an enabled tool.
func (p ToolPolicy) Enabled(name string) bool { return p.enabled[name] }

// PermissionMode is the preset, or empty.
func (p ToolPolicy) PermissionMode() PermissionMode { return p.permission }

// UniformApprovals reports that all tools get the same approval rules.
func (p ToolPolicy) UniformApprovals() bool {
	return p.permission == "" || p.permission == PermissionPermissive
}

func (p ToolPolicy) planWrite(name string, arguments map[string]any) bool {
	if name != "write" && name != "edit" {
		return false
	}
	inside := func(entry any) bool {
		object, _ := entry.(map[string]any)
		path, ok := object["path"].(string)
		return ok && inPlanDirectory(p.planRoots, path)
	}
	files, ok := arguments["files"]
	if !ok {
		return inside(arguments)
	}
	list, ok := files.([]any)
	return ok && len(list) > 0 && !slices.ContainsFunc(list, func(entry any) bool { return !inside(entry) })
}

// GuardDecision judges a tool call. The result is false without a guard.
func (p ToolPolicy) GuardDecision(name string, arguments map[string]any) (Decision, bool) {
	if p.guard == nil {
		return Decision{}, false
	}
	// computer_use acts outside the sandbox, so approval off and YOLO alone skip consent.
	if name == "computer_use" {
		return p.guard.applyApprovalPolicy(p.guard.ApprovalPolicy(), asked(RiskHigh,
			"sees your screen and controls the mouse and keyboard outside the sandbox; allow always covers every later action in this workspace")), true
	}
	if name != "bash" {
		return p.guard.CheckFileTool(name, arguments), true
	}
	command, ok := arguments["command"].(string)
	if !ok {
		return asked(RiskHigh, "bash command must be a string"), true
	}
	decision := p.guard.CheckCommand(command)
	if p.profile != nil {
		lax, strict := p.guard.PreviewCommand(command)
		p.profile.Record(NewProfileEntry(string(p.guard.ApprovalPolicy()),
			VerdictOf(lax), VerdictOf(strict), command, NowMillis()))
	}
	return decision, true
}

// AuthorizeCall authorizes a call and finds the calls that only read.
func (p ToolPolicy) AuthorizeCall(ctx context.Context, name string, readOnly bool, arguments map[string]any) error {
	if command, ok := arguments["command"].(string); ok && name == "bash" {
		if _, ok := ClassifyInspection(command); ok {
			readOnly = true
		}
		readOnly = readOnly || (p.guard != nil && p.guard.CommandReadOnly(command))
	}
	return p.Authorize(ctx, name, readOnly || p.planWrite(name, arguments))
}

// Authorize checks cancellation, the tool set and the mode.
func (p ToolPolicy) Authorize(ctx context.Context, name string, readOnly bool) error {
	switch {
	case ctx.Err() != nil:
		return ErrCancelled
	case !p.enabled[name]:
		return fmt.Errorf("%w: tool %s is not enabled", ErrDenied, quoteRust(name))
	case p.mode != ModeExec && !readOnly:
		return fmt.Errorf("%w: PLAN mode permits writes only under .agent-work/, through write and edit. Other file writes and mutating commands need EXEC. Read-only tools and read-only shell commands remain available", ErrDenied)
	}
	return nil
}
