// Bounded, durable goal control. A goal stops before it can loop, and success
// needs durable output.
package harness

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Goal limits.
const (
	GoalVersion        = 1
	GoalMaxTokens      = 50_000_000
	GoalMaxRetries     = 3
	GoalObjectiveChars = 2_000
	GoalMaxOutputs     = 32
	GoalMaxOutputBytes = 512
	goalMaxFileBytes   = 262_144
)

// GoalStatus is the state of a goal.
type GoalStatus string

// Goal states.
const (
	GoalActive    GoalStatus = "active"
	GoalPaused    GoalStatus = "paused"
	GoalCompleted GoalStatus = "completed"
	GoalStopped   GoalStatus = "stopped"
)

// GoalError is a refused goal or goal template request.
type GoalError string

func (e GoalError) Error() string { return string(e) }

// GoalBudget bounds one goal.
type GoalBudget struct {
	MaxTokens  uint64 `json:"max_tokens"`
	MaxRetries uint32 `json:"max_retries"`
}

// DefaultGoalBudget is the budget of a goal without an explicit one.
func DefaultGoalBudget() GoalBudget { return GoalBudget{GoalMaxTokens, 1} }

// UnmarshalJSON reads saved budgets without enforcing their removed time and
// turn limits. Only the old default token budget is upgraded.
func (b *GoalBudget) UnmarshalJSON(data []byte) error {
	var saved struct {
		protocol.Closed
		MaxTurns   *uint32 `json:"max_turns"`
		MaxSeconds *uint64 `json:"max_seconds"`
		MaxTokens  uint64  `json:"max_tokens"`
		MaxRetries uint32  `json:"max_retries"`
	}
	if err := protocol.Decode(data, &saved); err != nil {
		return err
	}
	if (saved.MaxTurns != nil || saved.MaxSeconds != nil) && saved.MaxTokens == 2_000_000 {
		saved.MaxTokens = GoalMaxTokens
	}
	*b = GoalBudget{saved.MaxTokens, saved.MaxRetries}
	return nil
}

func (b GoalBudget) validate() error {
	if b.MaxTokens == 0 || b.MaxTokens > GoalMaxTokens || b.MaxRetries > GoalMaxRetries {
		return GoalError("goal budget is outside the allowed bounds")
	}
	return nil
}

// Goal is the durable goal record.
type Goal struct {
	protocol.Closed
	ID         string     `json:"id"`
	Objective  string     `json:"objective"`
	Status     GoalStatus `json:"status"`
	Budget     GoalBudget `json:"budget"`
	Turns      uint32     `json:"turns"`
	Tokens     uint64     `json:"tokens"`
	Retries    uint32     `json:"retries"`
	StartedAt  uint64     `json:"started_at"`
	TaskDigest *string    `json:"task_digest"`
	// Outputs prove the result. Completion needs at least one.
	Outputs    []string `json:"outputs"`
	StopReason *string  `json:"stop_reason"`
	// ResumeForbidden is set when an uncertain mutation stops the goal.
	ResumeForbidden bool `json:"resume_forbidden"`
}

// GoalChange is a new goal and the record that it replaced.
type GoalChange struct {
	Goal
	PreviousGoal *Goal `json:"previous_goal"`
}

// GoalTemplate is a named reusable objective.
type GoalTemplate struct {
	protocol.Closed
	Name      string     `json:"name"`
	Title     string     `json:"title"`
	Objective string     `json:"objective"`
	Budget    GoalBudget `json:"budget"`
	// Builtin templates cannot be edited or deleted.
	Builtin bool `json:"builtin"`
}

func builtinGoalTemplates() []GoalTemplate {
	var out []GoalTemplate
	for _, item := range goalBuiltins {
		out = append(out, GoalTemplate{Name: item.name, Title: item.title, Objective: item.objective,
			Budget: DefaultGoalBudget(), Builtin: true})
	}
	return out
}

func isBuiltinGoal(name string) bool {
	return slices.ContainsFunc(builtinGoalTemplates(), func(t GoalTemplate) bool { return t.Name == name })
}

// GoalTemplates holds the built-in objectives and one owner-only file of custom
// entries below the private state directory.
type GoalTemplates struct{ path string }

// NewGoalTemplates opens the templates of a state directory.
func NewGoalTemplates(stateDir string) GoalTemplates {
	return GoalTemplates{filepath.Join(stateDir, "goal_templates.json")}
}

// readGoalFile reads one owner-only file without following a link.
func readGoalFile(path, label string) ([]byte, bool, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, false, nil
	}
	if err != nil {
		return nil, false, err
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return nil, false, err
	}
	if !info.Mode().IsRegular() || info.Mode().Perm()&0o077 != 0 {
		return nil, false, GoalError(label + " must be owner-only")
	}
	data, err := io.ReadAll(io.LimitReader(file, goalMaxFileBytes+1))
	if err != nil {
		return nil, false, err
	}
	if len(data) > goalMaxFileBytes {
		return nil, false, GoalError(label + " is too large")
	}
	return data, true, nil
}

func goalDirectory(path string) error {
	err := os.Mkdir(path, 0o700)
	if errors.Is(err, fs.ErrExist) {
		if info, failure := os.Stat(path); failure == nil && info.IsDir() {
			return nil
		}
	}
	return err
}

// writeGoalFile replaces a file atomically. An oversized value is refused,
// because a later read would reject it.
func writeGoalFile(path, label string, value any) error {
	data, err := protocol.Encode(value)
	if err != nil {
		return GoalError(label + " serialization failed")
	}
	if len(data) > goalMaxFileBytes {
		return GoalError(label + " is too large")
	}
	parent := filepath.Dir(path)
	if err := goalDirectory(parent); err != nil {
		return err
	}
	temporary, err := os.CreateTemp(parent, ".goal-*")
	if err != nil {
		return err
	}
	defer cleanup.Remove(temporary.Name())
	defer cleanup.Close(temporary)
	if _, err := temporary.Write(data); err != nil {
		return err
	}
	if err := temporary.Sync(); err != nil {
		return err
	}
	if err := temporary.Close(); err != nil {
		return err
	}
	if err := os.Rename(temporary.Name(), path); err != nil {
		return err
	}
	directory, err := os.Open(parent)
	if err != nil {
		return err
	}
	defer cleanup.Close(directory)
	return directory.Sync()
}

func (t GoalTemplates) readCustom() ([]GoalTemplate, error) {
	data, found, err := readGoalFile(t.path, "goal template file")
	if err != nil || !found {
		return nil, err
	}
	var templates []GoalTemplate
	if protocol.Decode(data, &templates) != nil {
		return nil, GoalError("goal template file has an invalid schema")
	}
	for index := range templates {
		templates[index].Builtin = false
	}
	return templates, nil
}

func (t GoalTemplates) writeCustom(templates []GoalTemplate) error {
	if templates == nil {
		templates = []GoalTemplate{}
	}
	return writeGoalFile(t.path, "goal template file", templates)
}

// List returns the built-ins and then the custom templates by name.
func (t GoalTemplates) List() ([]GoalTemplate, error) {
	custom, err := t.readCustom()
	if err != nil {
		return nil, err
	}
	slices.SortStableFunc(custom, func(a, b GoalTemplate) int { return strings.Compare(a.Name, b.Name) })
	return append(builtinGoalTemplates(), custom...), nil
}

// Get returns a template, or nil when the name is unknown.
func (t GoalTemplates) Get(name string) (*GoalTemplate, error) {
	templates, err := t.List()
	if err != nil {
		return nil, err
	}
	for index := range templates {
		if templates[index].Name == name {
			return &templates[index], nil
		}
	}
	return nil, nil
}

// Save adds a custom template.
func (t GoalTemplates) Save(name, title, objective string, budget GoalBudget) (GoalTemplate, error) {
	var none GoalTemplate
	name, err := goalTemplateName(name)
	if err != nil {
		return none, err
	}
	objective, err = goalTemplateObjective(objective)
	if err != nil {
		return none, err
	}
	title = strings.TrimSpace(title)
	if title == "" || utf8.RuneCountInString(title) > 80 {
		return none, GoalError("goal title must contain 1 to 80 characters")
	}
	if err := budget.validate(); err != nil {
		return none, err
	}
	existing, err := t.Get(name)
	if err != nil {
		return none, err
	}
	if existing != nil {
		return none, GoalError("a goal with this name already exists")
	}
	custom, err := t.readCustom()
	if err != nil {
		return none, err
	}
	template := GoalTemplate{Name: name, Title: title, Objective: objective, Budget: budget}
	return template, t.writeCustom(append(custom, template))
}

// Update replaces the objective of a custom template.
func (t GoalTemplates) Update(name, objective string) (GoalTemplate, error) {
	var none GoalTemplate
	name, err := goalTemplateName(name)
	if err != nil {
		return none, err
	}
	objective, err = goalTemplateObjective(objective)
	if err != nil {
		return none, err
	}
	if isBuiltinGoal(name) {
		return none, GoalError("built-in goals cannot be edited")
	}
	custom, err := t.readCustom()
	if err != nil {
		return none, err
	}
	for index := range custom {
		if custom[index].Name == name {
			custom[index].Objective = objective
			return custom[index], t.writeCustom(custom)
		}
	}
	return none, GoalError("no custom goal with this name exists")
}

// Delete removes a custom template.
func (t GoalTemplates) Delete(name string) error {
	if isBuiltinGoal(name) {
		return GoalError("built-in goals cannot be deleted")
	}
	custom, err := t.readCustom()
	if err != nil {
		return err
	}
	before := len(custom)
	custom = slices.DeleteFunc(custom, func(goal GoalTemplate) bool { return goal.Name == name })
	if len(custom) == before {
		return GoalError("no custom goal with this name exists")
	}
	return t.writeCustom(custom)
}

func goalTemplateName(name string) (string, error) {
	name = strings.TrimSpace(name)
	if name == "" || len(name) > 64 || !validGoalIdentity(name) {
		return "", GoalError("goal name must use 1-64 letters, digits, '-' or '_'")
	}
	return strings.ToLower(name), nil
}

func validGoalIdentity(text string) bool {
	return !strings.ContainsFunc(text, func(r rune) bool {
		return (r < 'a' || r > 'z') && (r < 'A' || r > 'Z') && (r < '0' || r > '9') && r != '-' && r != '_'
	})
}

func goalTemplateObjective(objective string) (string, error) {
	objective = strings.TrimSpace(objective)
	if objective == "" || utf8.RuneCountInString(objective) > GoalObjectiveChars {
		return "", GoalError("goal objective must contain 1 to 2000 characters")
	}
	return objective, nil
}

type savedGoal struct {
	protocol.Closed
	Version uint32 `json:"version"`
	Goal    *Goal  `json:"goal"`
}

// Goals holds one durable goal. Writes are atomic and owner-only.
type Goals struct{ path string }

// NewGoals opens the goal of a state directory.
func NewGoals(stateDir string) Goals { return Goals{filepath.Join(stateDir, "goal.json")} }

// SessionGoals opens the goal of one session. The session identity is part of
// the path, so another session cannot read or change this goal.
func SessionGoals(stateDir, session string) (Goals, error) {
	if session == "" || len(session) > 128 || !validGoalIdentity(session) {
		return Goals{}, GoalError("goal session identity is invalid")
	}
	return Goals{filepath.Join(stateDir, "goals", session+".json")}, nil
}

// Path is the goal record.
func (g Goals) Path() string { return g.path }

// Mutations are serialized on a stable sidecar, not on the replaced record.
func (g Goals) lock() (*os.File, error) {
	if err := goalDirectory(filepath.Dir(g.path)); err != nil {
		return nil, err
	}
	path := strings.TrimSuffix(g.path, ".json") + ".lock"
	file, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0o600)
	if err != nil {
		return nil, err
	}
	fail := func(err error) (*os.File, error) {
		cleanup.Close(file)
		return nil, err
	}
	info, err := file.Stat()
	if err != nil {
		return fail(err)
	}
	if !info.Mode().IsRegular() {
		return fail(GoalError("goal lock must be a regular file"))
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok || info.Mode().Perm()&0o077 != 0 || int(stat.Uid) != os.Geteuid() || stat.Nlink != 1 {
		return fail(GoalError("goal lock must be private and owned"))
	}
	for {
		if err = syscall.Flock(int(file.Fd()), syscall.LOCK_EX); err != syscall.EINTR {
			break
		}
	}
	if err != nil {
		return fail(err)
	}
	return file, nil
}

func (g Goals) read() (savedGoal, error) {
	empty := savedGoal{Version: GoalVersion}
	data, found, err := readGoalFile(g.path, "goal file")
	if err != nil || !found {
		return empty, err
	}
	var saved savedGoal
	if protocol.Decode(data, &saved) != nil || saved.Goal != nil && !saved.Goal.Status.valid() {
		return empty, GoalError("goal file has an invalid schema")
	}
	if saved.Version != GoalVersion {
		return empty, GoalError("goal file version is not supported")
	}
	return saved, nil
}

func (s GoalStatus) valid() bool {
	return s == GoalActive || s == GoalPaused || s == GoalCompleted || s == GoalStopped
}

// Load returns the recorded goal, or nil.
func (g Goals) Load() (*Goal, error) {
	saved, err := g.read()
	return saved.Goal, err
}

// Start records a goal. An active or paused goal blocks a new one.
func (g Goals) Start(objective string, budget GoalBudget, taskDigest *string) (Goal, error) {
	change, err := g.start(objective, budget, taskDigest, false)
	return change.Goal, err
}

// Replace records a goal over any open goal and returns the earlier record.
func (g Goals) Replace(objective string, budget GoalBudget, taskDigest *string) (GoalChange, error) {
	return g.start(objective, budget, taskDigest, true)
}

func (g Goals) start(objective string, budget GoalBudget, taskDigest *string, replace bool) (GoalChange, error) {
	var none GoalChange
	objective = strings.TrimSpace(objective)
	if objective == "" || utf8.RuneCountInString(objective) > GoalObjectiveChars ||
		!strings.ContainsFunc(objective, func(r rune) bool { return !unicode.IsControl(r) }) {
		return none, GoalError("goal objective must contain 1 to 2000 characters")
	}
	if err := budget.validate(); err != nil {
		return none, err
	}
	lock, err := g.lock()
	if err != nil {
		return none, err
	}
	defer cleanup.Close(lock)
	saved, err := g.read()
	if err != nil {
		return none, err
	}
	if !replace && saved.Goal != nil && (saved.Goal.Status == GoalActive || saved.Goal.Status == GoalPaused) {
		return none, GoalError("a goal is already open; stop it before starting another")
	}
	goal := Goal{ID: fmt.Sprintf("goal-%016x", rand.Uint64()), Objective: objective, Status: GoalActive,
		Budget: budget, StartedAt: models.Now(), TaskDigest: taskDigest, Outputs: []string{}}
	previous := saved.Goal
	saved.Goal = &goal
	if err := writeGoalFile(g.path, "goal file", &saved); err != nil {
		return none, err
	}
	return GoalChange{goal, previous}, nil
}

func (g Goals) update(change func(*Goal) error) (Goal, error) {
	var none Goal
	lock, err := g.lock()
	if err != nil {
		return none, err
	}
	defer cleanup.Close(lock)
	saved, err := g.read()
	if err != nil {
		return none, err
	}
	if saved.Goal == nil {
		return none, GoalError("no goal is recorded")
	}
	if err := change(saved.Goal); err != nil {
		return none, err
	}
	if err := writeGoalFile(g.path, "goal file", &saved); err != nil {
		return none, err
	}
	return *saved.Goal, nil
}

func (g *Goal) requireActive() error {
	if g.Status != GoalActive {
		return GoalError("goal is not active")
	}
	return nil
}

func (g *Goal) halt(reason string) {
	g.Status, g.StopReason = GoalStopped, &reason
}

func saturatingIncrement(value uint32) uint32 {
	if value+1 == 0 {
		return value
	}
	return value + 1
}

// RecordTurn counts one turn and enforces the token budget.
func (g Goals) RecordTurn(tokens uint64) (Goal, error) {
	return g.update(func(goal *Goal) error {
		if err := goal.requireActive(); err != nil {
			return err
		}
		goal.Turns = saturatingIncrement(goal.Turns)
		if goal.Tokens+tokens < goal.Tokens {
			goal.Tokens = ^uint64(0)
		} else {
			goal.Tokens += tokens
		}
		if goal.Tokens >= goal.Budget.MaxTokens {
			goal.halt("token budget exhausted")
		}
		return nil
	})
}

// Complete needs durable outputs. A second completion is refused.
func (g Goals) Complete(outputs []string) (Goal, error) {
	return g.update(func(goal *Goal) error {
		if err := goal.requireActive(); err != nil {
			return err
		}
		if len(outputs) == 0 || len(outputs) > GoalMaxOutputs {
			return GoalError("goal completion needs 1 to 32 durable outputs")
		}
		for _, output := range outputs {
			if strings.TrimSpace(output) == "" || len(output) > GoalMaxOutputBytes || strings.ContainsAny(output, "\r\n") {
				return GoalError("goal output is invalid")
			}
		}
		goal.Outputs = slices.Clone(outputs)
		goal.Status, goal.StopReason = GoalCompleted, nil
		return nil
	})
}

// Pause suspends an active goal.
func (g Goals) Pause() (Goal, error) {
	return g.update(func(goal *Goal) error {
		if err := goal.requireActive(); err != nil {
			return err
		}
		goal.Status = GoalPaused
		return nil
	})
}

// Resume restarts a goal without resetting its budgets. It is refused after an
// uncertain effect.
func (g Goals) Resume() (Goal, error) {
	return g.update(func(goal *Goal) error {
		if goal.Status != GoalPaused && goal.Status != GoalStopped {
			return GoalError("goal is not paused or stopped")
		}
		if goal.ResumeForbidden {
			return GoalError("goal stopped after an uncertain effect; a decision is required")
		}
		reason := ""
		if goal.StopReason != nil {
			reason = *goal.StopReason
		}
		if reason == "task list changed" {
			return GoalError("goal task list changed; start a new goal")
		}
		exhausted := ""
		if goal.Tokens >= goal.Budget.MaxTokens {
			exhausted = fmt.Sprintf("token budget exhausted (%d/%d)", goal.Tokens, goal.Budget.MaxTokens)
		} else if reason == "retry budget exhausted" {
			exhausted = fmt.Sprintf("retry budget exhausted (%d/%d)", goal.Retries, goal.Budget.MaxRetries)
		}
		if exhausted != "" {
			return GoalError("goal " + exhausted + "; use /goal set <objective> to start a new bounded run")
		}
		goal.Status, goal.StopReason = GoalActive, nil
		return nil
	})
}

// Stop ends the goal for a stated reason. Cancellation uses the same path.
func (g Goals) Stop(reason string) (Goal, error) { return g.stop(reason, false) }

// StopUncertain ends the goal after an uncertain mutation and forbids a resume.
func (g Goals) StopUncertain(reason string) (Goal, error) { return g.stop(reason, true) }

func (g Goals) stop(reason string, forbid bool) (Goal, error) {
	if strings.TrimSpace(reason) == "" || len(reason) > 200 {
		return Goal{}, GoalError("goal stop reason must contain 1 to 200 characters")
	}
	return g.update(func(goal *Goal) error {
		if goal.Status == GoalCompleted || goal.Status == GoalStopped {
			return GoalError("goal is already finished")
		}
		goal.halt(strings.TrimSpace(reason))
		goal.ResumeForbidden = goal.ResumeForbidden || forbid
		return nil
	})
}

// RecordRetry counts one bounded retry.
func (g Goals) RecordRetry() (Goal, error) {
	return g.update(func(goal *Goal) error {
		if err := goal.requireActive(); err != nil {
			return err
		}
		if goal.Retries >= goal.Budget.MaxRetries {
			goal.halt("retry budget exhausted")
			return nil
		}
		goal.Retries++
		return nil
	})
}

// CheckTasks stops the goal when the task list changed.
func (g Goals) CheckTasks(digest string) (Goal, error) {
	return g.update(func(goal *Goal) error {
		if goal.Status == GoalActive && (goal.TaskDigest == nil || *goal.TaskDigest != digest) {
			goal.halt("task list changed")
		}
		return nil
	})
}

// Clear removes the goal record. An absent goal is a success.
func (g Goals) Clear() error {
	lock, err := g.lock()
	if err != nil {
		return err
	}
	defer cleanup.Close(lock)
	saved, err := g.read()
	if err != nil || saved.Goal == nil {
		return err
	}
	saved.Goal = nil
	return writeGoalFile(g.path, "goal file", &saved)
}
