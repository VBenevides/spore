// Durable task metadata remains separate from tool authority and chat history.
package harness

import (
	"context"
	"crypto/sha256"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"sync"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

type selectedTaskBoard struct {
	saved   savedTaskBoard
	storage *taskStorage
	failed  bool
}

// Tasks owns the selected session's task board and its filesystem lock.
type Tasks struct {
	mu       sync.Mutex
	selected *selectedTaskBoard
	root     string
	changed  *latestWatch[protocol.TaskBoard]
}

func cloneTaskBoard(board protocol.TaskBoard) protocol.TaskBoard {
	board.Phases = slices.Clone(board.Phases)
	for i := range board.Phases {
		board.Phases[i].Tasks = slices.Clone(board.Phases[i].Tasks)
		for j := range board.Phases[i].Tasks {
			if p := board.Phases[i].Tasks[j].Evidence; p != nil {
				value := *p
				board.Phases[i].Tasks[j].Evidence = &value
			}
		}
	}
	return board
}
func OpenTasks(root, session string) (*Tasks, error) {
	storage, saved, err := openTaskStorage(root, session)
	if err != nil {
		return nil, err
	}
	return &Tasks{root: root, selected: &selectedTaskBoard{saved: saved, storage: storage}, changed: newLatestWatch(saved.Board, cloneTaskBoard)}, nil
}
func (t *Tasks) Subscribe() *Subscription[protocol.TaskBoard] { return t.changed.subscribe() }
func (t *Tasks) Select(session string) error {
	storage, saved, err := openTaskStorage(t.root, session)
	if err != nil {
		return err
	}
	next := &selectedTaskBoard{storage: storage, saved: saved}
	t.mu.Lock()
	defer t.mu.Unlock()
	previous := t.selected
	if previous == nil {
		cleanup.Report(storage.close())
		return errors.New("task storage is closed")
	}
	t.selected = next
	cleanup.Report(previous.storage.close())
	t.changed.publish(saved.Board)
	return nil
}
func (t *Tasks) Close() error {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.selected == nil {
		return nil
	}
	err := t.selected.storage.close()
	t.selected = nil
	t.changed.closeAll()
	return err
}
func (t *Tasks) Read(session string) (protocol.TaskBoard, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.selected == nil {
		return protocol.TaskBoard{}, errors.New("task storage is closed")
	}
	if t.selected.failed {
		return protocol.TaskBoard{}, errors.New("task storage failed; reopen the session to inspect durable state")
	}
	if t.selected.saved.Board.SessionID != session {
		return protocol.TaskBoard{}, errors.New("stale task session identity")
	}
	return cloneTaskBoard(t.selected.saved.Board), nil
}
func taskUpdateSignature(update protocol.TaskUpdate) (string, error) {
	// Rust hashes struct-field order, not the canonical protocol key order.
	data, err := json.Marshal(update, json.Deterministic(true))
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("%x", sha256.Sum256(data)), nil
}
func (t *Tasks) Update(update protocol.TaskUpdate) (protocol.TaskBoard, error) {
	if err := update.Validate(); err != nil {
		return protocol.TaskBoard{}, err
	}
	signature, err := taskUpdateSignature(update)
	if err != nil {
		return protocol.TaskBoard{}, err
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	selected := t.selected
	if selected == nil {
		return protocol.TaskBoard{}, errors.New("task storage is closed")
	}
	if selected.failed {
		return protocol.TaskBoard{}, errors.New("task storage failed; no further updates are safe")
	}
	if selected.saved.Board.SessionID != update.Session {
		return protocol.TaskBoard{}, errors.New("stale task session identity")
	}
	if previous := selected.saved.Previous; previous != nil {
		revision, ok := valueUint(previous[0])
		prior, valid := valueString(previous[1])
		if ok && valid && revision == update.Revision && prior == signature {
			return cloneTaskBoard(selected.saved.Board), nil
		}
	}
	if update.Revision != selected.saved.Board.Revision {
		return protocol.TaskBoard{}, errors.New("task revision changed; read the current board before retrying")
	}
	board, err := selected.saved.Board.Apply(update.Change)
	if err != nil {
		return protocol.TaskBoard{}, err
	}
	saved := savedTaskBoard{Board: board, Previous: &[2]jsontext.Value{mustJSON(update.Revision), mustJSON(signature)}}
	if err := selected.storage.save(saved); err != nil {
		selected.failed = true
		return protocol.TaskBoard{}, err
	}
	selected.saved = saved
	t.changed.publish(board)
	return cloneTaskBoard(board), nil
}
func (t *Tasks) Definition() models.ToolDefinition {
	t.mu.Lock()
	session := ""
	if t.selected != nil {
		session = t.selected.saved.Board.SessionID
	}
	t.mu.Unlock()
	return models.ToolDefinition{Name: "todo", Description: fmt.Sprintf("Read or update the durable phased task board for session %s. Supply session only to read. To update, supply the last revision and a change. Operations: init(phases of name/tasks), append(phase/tasks), start(task), complete(task/evidence), drop(task/reason). Task titles are unique identities. One task is active. Completed evidence is retained. Metadata cannot grant execution authority.", session), Parameters: jsontext.Value(`{"type":"object","additionalProperties":false,"required":["session"],"properties":{"session":{"type":"string"},"revision":{"type":"integer","minimum":0},"change":{"type":"object","description":"Strict tagged change: op=init|append|start|complete|drop with the documented operation fields."}}}`)}
}
func (*Tasks) ReadOnly() bool { return true }
func (t *Tasks) Execute(ctx context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	if ctx.Err() != nil {
		return "", sandbox.ErrCancelled
	}
	var args struct {
		protocol.Closed
		Session  string               `json:"session"`
		Revision *uint64              `json:"revision"`
		Change   *protocol.TaskChange `json:"change"`
	}
	if err := protocol.Decode(arguments, &args); err != nil {
		return "", questionDenied(err.Error())
	}
	var board protocol.TaskBoard
	var err error
	switch {
	case args.Revision == nil && args.Change == nil:
		board, err = t.Read(args.Session)
	case args.Revision != nil && args.Change != nil:
		board, err = t.Update(protocol.TaskUpdate{Session: args.Session, Revision: *args.Revision, Change: *args.Change})
	default:
		return "", questionDenied("task updates require both revision and change")
	}
	if err != nil {
		return "", err
	}
	return string(mustJSON(board)), nil
}

var _ agent.Tool = (*Tasks)(nil)
