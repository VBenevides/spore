package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"math"
	"slices"
	"strings"
	"unicode"
)

// TaskStatus is the state of one task.
type TaskStatus uint8

// Task states.
const (
	TaskPending TaskStatus = iota
	TaskActive
	TaskCompleted
	TaskDropped
)

var taskStatuses = []string{"pending", "active", "completed", "dropped"}

// MarshalText writes the wire name.
func (v TaskStatus) MarshalText() ([]byte, error) { return enumText(taskStatuses, v) }

// UnmarshalText reads the wire name.
func (v *TaskStatus) UnmarshalText(b []byte) error { return parseEnum(taskStatuses, b, v) }

// Task is one unit of work. Only a finished task has evidence.
type Task struct {
	Title    string     `json:"title"`
	Status   TaskStatus `json:"status"`
	Evidence *string    `json:"evidence"`
}

func (Task) closed() {}

// TaskPhase is a named group of tasks.
type TaskPhase struct {
	Name  string `json:"name"`
	Tasks []Task `json:"tasks"`
}

func (TaskPhase) closed() {}

// TaskBoard is the task list of one session.
type TaskBoard struct {
	SessionID string      `json:"session_id"`
	Revision  uint64      `json:"revision"`
	Phases    []TaskPhase `json:"phases"`
}

func (TaskBoard) closed() {}

// PlannedPhase is a phase in an init change.
type PlannedPhase struct {
	Name  string   `json:"name"`
	Tasks []string `json:"tasks"`
}

func (PlannedPhase) closed() {}

// TaskChange is one board operation. Op selects the fields that apply.
type TaskChange struct {
	Op       string         `json:"op"`
	Phases   []PlannedPhase `json:"phases,omitzero" wire:"default"`
	Phase    *string        `json:"phase,omitzero"`
	Tasks    []string       `json:"tasks,omitzero" wire:"default"`
	Task     *string        `json:"task,omitzero"`
	Evidence *string        `json:"evidence,omitzero"`
	Reason   *string        `json:"reason,omitzero"`
}

var changeFields = map[string][]string{
	"init":     {"phases"},
	"append":   {"phase", "tasks"},
	"start":    {"task"},
	"complete": {"task", "evidence"},
	"drop":     {"task", "reason"},
}

// UnmarshalJSON requires exactly the fields of the operation.
func (c *TaskChange) UnmarshalJSON(data []byte) error {
	var members map[string]jsontext.Value
	if err := json.Unmarshal(data, &members); err != nil {
		return err
	}
	var op string
	if err := json.Unmarshal(members["op"], &op); err != nil {
		return errors.New(`missing field "op"`)
	}
	fields, ok := changeFields[op]
	if !ok {
		return fmt.Errorf("unknown variant %q", op)
	}
	for _, name := range fields {
		if value, ok := members[name]; !ok || value.Kind() == 'n' {
			return fmt.Errorf("missing field %q", name)
		}
	}
	if len(members) != len(fields)+1 {
		return errors.New("unknown field in task change")
	}
	type plain TaskChange
	var change plain
	if err := Decode(data, &change); err != nil {
		return err
	}
	*c = TaskChange(change)
	return nil
}

// TaskUpdate applies a change to one board revision.
type TaskUpdate struct {
	Session  string     `json:"session"`
	Revision uint64     `json:"revision"`
	Change   TaskChange `json:"change"`
}

func (TaskUpdate) closed() {}

var errTasks = invalid("invalid bounded task state")

// Validate checks the identity and the encoded size.
func (u TaskUpdate) Validate() error {
	data, err := json.Marshal(u)
	if err != nil || !ValidDisplaySession(u.Session) || len(data) > 32_768 {
		return errTasks
	}
	return nil
}

func taskText(value string, max int) bool {
	return !isBlank(value) && len(value) <= max &&
		!strings.ContainsFunc(value, func(r rune) bool { return unicode.IsControl(r) && r != '\n' })
}

func isOpen(s TaskStatus) bool { return s == TaskPending || s == TaskActive }

// Validate checks bounds, unique names, evidence, and the single active task.
func (b TaskBoard) Validate() error {
	if !ValidDisplaySession(b.SessionID) || len(b.Phases) > 16 || b.Revision == 0 && len(b.Phases) > 0 {
		return errTasks
	}
	phases, titles := map[string]bool{}, map[string]bool{}
	active, open := 0, false
	for _, phase := range b.Phases {
		if !taskText(phase.Name, 64) || strings.Contains(phase.Name, "\n") || phases[phase.Name] || len(phase.Tasks) == 0 {
			return errTasks
		}
		phases[phase.Name] = true
		for _, task := range phase.Tasks {
			evidence := task.Evidence == nil
			if !isOpen(task.Status) {
				evidence = task.Evidence != nil && taskText(*task.Evidence, 2000)
			}
			if !taskText(task.Title, 200) || strings.Contains(task.Title, "\n") || titles[task.Title] || !evidence {
				return errTasks
			}
			titles[task.Title] = true
			open = open || isOpen(task.Status)
			if task.Status == TaskActive {
				active++
			}
		}
	}
	if len(titles) > 128 || active > 1 || open && active != 1 {
		return errTasks
	}
	return nil
}

func pendingTasks(titles []string) []Task {
	tasks := make([]Task, len(titles))
	for i, title := range titles {
		tasks[i] = Task{Title: title}
	}
	return tasks
}

func (b *TaskBoard) find(match func(*Task) bool) *Task {
	for i := range b.Phases {
		for j := range b.Phases[i].Tasks {
			if match(&b.Phases[i].Tasks[j]) {
				return &b.Phases[i].Tasks[j]
			}
		}
	}
	return nil
}

func deref(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

// Apply returns the next revision. It does not change b.
func (b TaskBoard) Apply(change TaskChange) (TaskBoard, error) {
	if err := b.Validate(); err != nil {
		return TaskBoard{}, err
	}
	next := b
	next.Phases = slices.Clone(b.Phases)
	for i := range next.Phases {
		next.Phases[i].Tasks = slices.Clone(next.Phases[i].Tasks)
	}
	title := deref(change.Task)
	switch change.Op {
	case "init":
		if len(next.Phases) > 0 {
			return TaskBoard{}, invalid("task initialization cannot overwrite saved work")
		}
		if len(change.Phases) == 0 {
			return TaskBoard{}, errTasks
		}
		for _, phase := range change.Phases {
			next.Phases = append(next.Phases, TaskPhase{phase.Name, pendingTasks(phase.Tasks)})
		}
	case "append":
		if len(change.Tasks) == 0 {
			return TaskBoard{}, errTasks
		}
		name := deref(change.Phase)
		added := pendingTasks(change.Tasks)
		if i := slices.IndexFunc(next.Phases, func(p TaskPhase) bool { return p.Name == name }); i >= 0 {
			next.Phases[i].Tasks = append(next.Phases[i].Tasks, added...)
		} else {
			next.Phases = append(next.Phases, TaskPhase{name, added})
		}
	case "start":
		if next.find(func(t *Task) bool { return t.Title == title && isOpen(t.Status) }) == nil {
			return TaskBoard{}, errTasks
		}
		next.find(func(t *Task) bool {
			if t.Status == TaskActive {
				t.Status = TaskPending
			}
			if t.Title == title {
				t.Status = TaskActive
			}
			return false
		})
	case "complete", "drop":
		status, evidence := TaskCompleted, change.Evidence
		if change.Op == "drop" {
			status, evidence = TaskDropped, change.Reason
		}
		task := next.find(func(t *Task) bool {
			return t.Title == title && (t.Status == TaskActive || status == TaskDropped && t.Status == TaskPending)
		})
		if task == nil {
			return TaskBoard{}, errTasks
		}
		text := deref(evidence)
		task.Status, task.Evidence = status, &text
	default:
		return TaskBoard{}, errTasks
	}
	if next.find(func(t *Task) bool { return t.Status == TaskActive }) == nil {
		if task := next.find(func(t *Task) bool { return t.Status == TaskPending }); task != nil {
			task.Status = TaskActive
		}
	}
	if next.Revision == math.MaxUint64 {
		return TaskBoard{}, errTasks
	}
	next.Revision++
	if err := next.Validate(); err != nil {
		return TaskBoard{}, err
	}
	return next, nil
}
