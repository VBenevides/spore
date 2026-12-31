// Persistent, owner-only approval grants scoped to one workspace. Invalid
// state fails closed to prompting instead of blocking startup.
package harness

import (
	"encoding/json/jsontext"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	approvalGrantsVersion      = 1
	approvalGrantsFile         = "approval-grants.json"
	approvalGrantsMaxFile      = 2 * 1024 * 1024
	approvalGrantsMaxEntries   = 256
	approvalGrantsMaxToolBytes = 128
	approvalGrantsMaxScope     = 8_192
)

type approvalGrant struct {
	protocol.Closed
	Workspace string `json:"workspace"`
	Tool      string `json:"tool"`
	Scope     string `json:"scope"`
}

type savedApprovalGrants struct {
	protocol.Closed
	Version uint32          `json:"version"`
	Grants  []approvalGrant `json:"grants"`
}

// ApprovalGrants is the exact tool/scope grant store for one workspace.
type ApprovalGrants struct {
	mu        sync.Mutex
	grants    []approvalGrant
	path      string
	workspace string
}

func approvalGrantPath(stateDir string) string {
	return filepath.Join(stateDir, approvalGrantsFile)
}

func validApprovalGrantKey(workspace, tool, scope string) bool {
	return workspace != "" && tool != "" && len(tool) <= approvalGrantsMaxToolBytes &&
		scope != "" && len(scope) <= approvalGrantsMaxScope
}

func (g approvalGrant) matches(workspace, tool, scope string) bool {
	return g.Workspace == workspace && g.Tool == tool && g.Scope == scope
}

// OpenApprovalGrants loads the persistent store for one workspace. Any
// invalid state starts empty so the next request prompts.
func OpenApprovalGrants(stateDir, workspace string) *ApprovalGrants {
	resolved, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		resolved = workspace
	}
	path := approvalGrantPath(stateDir)
	grants, ok := loadApprovalGrants(path)
	if !ok {
		grants = nil
	}
	return &ApprovalGrants{grants: grants, path: path, workspace: resolved}
}

// DisabledApprovalGrants is a non-persistent store that never allows.
func DisabledApprovalGrants() *ApprovalGrants {
	return &ApprovalGrants{}
}

func loadApprovalGrants(path string) ([]approvalGrant, bool) {
	info, err := os.Lstat(path)
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			return []approvalGrant{}, true
		}
		return nil, false
	}
	if info.Mode()&fs.ModeSymlink != 0 {
		return nil, false
	}
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, false
	}
	defer cleanup.Close(file)
	stat, err := file.Stat()
	if err != nil || !stat.Mode().IsRegular() || stat.Size() > approvalGrantsMaxFile || stat.Mode().Perm()&0o077 != 0 {
		return nil, false
	}
	bytes, err := io.ReadAll(io.LimitReader(file, approvalGrantsMaxFile+1))
	if err != nil || len(bytes) > approvalGrantsMaxFile {
		return nil, false
	}
	var saved savedApprovalGrants
	if protocolDecodeStrict(bytes, &saved) != nil || saved.Version != approvalGrantsVersion || len(saved.Grants) > approvalGrantsMaxEntries {
		return nil, false
	}
	for _, grant := range saved.Grants {
		if !validApprovalGrantKey(grant.Workspace, grant.Tool, grant.Scope) {
			return nil, false
		}
	}
	return saved.Grants, true
}

func protocolDecodeStrict(data []byte, out any) error { return protocol.Decode(data, out) }

func saveApprovalGrants(path string, grants []approvalGrant) error {
	bytes, err := encodeJSON(savedApprovalGrants{Version: approvalGrantsVersion, Grants: grants})
	if err != nil {
		return err
	}
	if len(bytes) > approvalGrantsMaxFile {
		return errors.New("approval grants file exceeds bounds")
	}
	parent := filepath.Dir(path)
	temporary, err := os.CreateTemp(parent, ".tmp*")
	if err != nil {
		return err
	}
	name := temporary.Name()
	fail := func(err error) error {
		cleanup.Close(temporary)
		cleanup.Remove(name)
		return err
	}
	if err := temporary.Chmod(0o600); err != nil {
		return fail(err)
	}
	if _, err := temporary.Write(bytes); err != nil {
		return fail(err)
	}
	if err := temporary.Sync(); err != nil {
		return fail(err)
	}
	if err := temporary.Close(); err != nil {
		cleanup.Remove(name)
		return err
	}
	if err := os.Rename(name, path); err != nil {
		cleanup.Remove(name)
		return err
	}
	dir, err := os.Open(parent)
	if err != nil {
		return err
	}
	err = dir.Sync()
	cleanup.Close(dir)
	return err
}

// Allows matches exact workspace, tool, and scope only.
func (g *ApprovalGrants) Allows(tool, scope string) bool {
	if g == nil {
		return false
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.workspace == "" {
		return false
	}
	for _, grant := range g.grants {
		if grant.matches(g.workspace, tool, scope) {
			return true
		}
	}
	return false
}

// Insert persists one exact grant, dropping the oldest entry at the bound.
func (g *ApprovalGrants) Insert(tool, scope string) error {
	if g == nil {
		return errors.New("invalid approval grant key")
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	if !validApprovalGrantKey(g.workspace, tool, scope) {
		return errors.New("invalid approval grant key")
	}
	next := make([]approvalGrant, 0, len(g.grants)+1)
	for _, grant := range g.grants {
		if !grant.matches(g.workspace, tool, scope) {
			next = append(next, grant)
		}
	}
	next = append(next, approvalGrant{Workspace: g.workspace, Tool: tool, Scope: scope})
	for len(next) > approvalGrantsMaxEntries {
		next = next[1:]
	}
	if g.path != "" {
		if err := saveApprovalGrants(g.path, next); err != nil {
			return err
		}
	}
	g.grants = next
	return nil
}

// ApprovalGrantKey is the exact key of a tool call. No trimming or
// normalization is applied.
func ApprovalGrantKey(call models.ToolCall) (string, string, bool) {
	if call.Name == "" || len(call.Name) > approvalGrantsMaxToolBytes {
		return "", "", false
	}
	var scope string
	switch call.Name {
	case "computer_use":
		// A grant for one point of the screen would be useless.
		scope = "desktop"
	case "bash", "read", "write", "edit":
		field := "path"
		if call.Name == "bash" {
			field = "command"
		}
		o, ok := parseObject(call.Arguments)
		if !ok {
			return "", "", false
		}
		scope, ok = objectString(o, field)
		if !ok {
			return "", "", false
		}
	default:
		canonical, ok := canonicalToolArguments(call.Arguments)
		if !ok {
			return "", "", false
		}
		scope = string(canonical)
	}
	if scope == "" || len(scope) > approvalGrantsMaxScope {
		return "", "", false
	}
	return call.Name, scope, true
}

func sortedJSONString(text string) string {
	quoted, _ := jsontext.AppendQuote(nil, text)
	return string(quoted)
}

// canonicalJSONValue serializes parsed JSON with sorted object keys and
// compact separators, matching serde_json Value serialization.
func canonicalJSONValue(value jsontext.Value) (string, bool) {
	switch value.Kind() {
	case '{':
		o, ok := parseObject(value)
		if !ok {
			return "", false
		}
		keys := make([]string, 0, len(o))
		for key := range o {
			keys = append(keys, key)
		}
		slices.Sort(keys)
		var out strings.Builder
		out.WriteByte('{')
		for i, key := range keys {
			if i > 0 {
				out.WriteByte(',')
			}
			out.WriteString(sortedJSONString(key))
			out.WriteByte(':')
			item, ok := canonicalJSONValue(o[key])
			if !ok {
				return "", false
			}
			out.WriteString(item)
		}
		out.WriteByte('}')
		return out.String(), true
	case '[':
		items, ok := parseArray(value)
		if !ok {
			return "", false
		}
		var out strings.Builder
		out.WriteByte('[')
		for i, item := range items {
			if i > 0 {
				out.WriteByte(',')
			}
			text, ok := canonicalJSONValue(item)
			if !ok {
				return "", false
			}
			out.WriteString(text)
		}
		out.WriteByte(']')
		return out.String(), true
	case '"':
		text, ok := valueString(value)
		if !ok {
			return "", false
		}
		return sortedJSONString(text), true
	case '0', 'n', 't', 'f':
		return string(value), true
	}
	return "", false
}

func canonicalToolArguments(value jsontext.Value) (jsontext.Value, bool) {
	text, ok := canonicalJSONValue(value)
	if !ok {
		return nil, false
	}
	return jsontext.Value(text), true
}

// canonicalObject serializes entries with sorted keys.
func canonicalObject(entries map[string]jsontext.Value) jsontext.Value {
	keys := make([]string, 0, len(entries))
	for key := range entries {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	var out strings.Builder
	out.WriteByte('{')
	for i, key := range keys {
		if i > 0 {
			out.WriteByte(',')
		}
		out.WriteString(sortedJSONString(key))
		out.WriteByte(':')
		text, ok := canonicalJSONValue(entries[key])
		if !ok {
			text = string(entries[key])
		}
		out.WriteString(text)
	}
	out.WriteByte('}')
	return jsontext.Value(out.String())
}
