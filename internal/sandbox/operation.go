package sandbox

import (
	"context"
	"encoding/json/jsontext"
	"os"
	"path/filepath"

	"github.com/VBenevides/spore/internal/policy"
)

// OperationKind names the work of one call.
type OperationKind string

const (
	OpRead              OperationKind = "read"
	OpReadBatch         OperationKind = "read_batch"
	OpReadRaw           OperationKind = "read_raw"
	OpReadRawSlice      OperationKind = "read_raw_slice"
	OpWrite             OperationKind = "write"
	OpEdit              OperationKind = "edit"
	OpVerifiedEdit      OperationKind = "verified_edit"
	OpVerifiedEditBatch OperationKind = "verified_edit_batch"
	OpVerifiedEditFiles OperationKind = "verified_edit_files"
	OpFingerprint       OperationKind = "fingerprint"
	OpSearch            OperationKind = "search"
	OpASTSearch         OperationKind = "ast_search"
	OpInspect           OperationKind = "inspect"
	OpShell             OperationKind = "shell"
	OpManagedShell      OperationKind = "managed_shell"
	OpMCP               OperationKind = "mcp"
	OpLSP               OperationKind = "lsp"
	OpDebug             OperationKind = "debug"
)

// Operation is one call. Each kind uses its own fields.
type Operation struct {
	Kind      OperationKind `json:"operation"`
	Path      string        `json:"path,omitzero"`
	Offset    int           `json:"offset,omitzero"`
	Limit     int           `json:"limit,omitzero"`
	Content   string        `json:"content,omitzero"`
	Command   string        `json:"command,omitzero"`
	TimeoutMS uint64        `json:"timeout_ms,omitzero"`
	// Live is the path prefix for the files of a managed job.
	Live       string            `json:"live,omitzero"`
	Requests   []ReadRequest     `json:"requests,omitzero"`
	Inspection policy.Inspection `json:"inspection,omitzero"`
	Files      []Operation       `json:"files,omitzero"`
	// The fields of the verified edits. OpVerifiedEdit uses OldText and
	// NewText, and OpVerifiedEditBatch uses Edits.
	OldText        string      `json:"old_text,omitzero"`
	NewText        string      `json:"new_text,omitzero"`
	Edits          []EditEntry `json:"edits,omitzero"`
	ExpectedSHA256 string      `json:"expected_sha256,omitzero"`
	ReadStart      int         `json:"read_start,omitzero"`
	ReadEnd        int         `json:"read_end,omitzero"`
	// The fields of a search. Queries replaces Query when it is not empty.
	Query           string     `json:"query,omitzero"`
	Queries         []string   `json:"queries,omitzero"`
	SearchKind      SearchKind `json:"kind,omitzero"`
	Include         []string   `json:"include,omitzero"`
	Exclude         []string   `json:"exclude,omitzero"`
	Regex           bool       `json:"regex,omitzero"`
	CaseInsensitive bool       `json:"case_insensitive,omitzero"`
	Context         int        `json:"context,omitzero"`
	FilesOnly       bool       `json:"files_only,omitzero"`
	// The fields of an AST search.
	Pattern string `json:"pattern,omitzero"`
	// The fields of a debugger or browser session. Messages are the debug
	// requests or the browser commands.
	Program   string           `json:"program,omitzero"`
	Arguments []string         `json:"arguments,omitzero"`
	Messages  []jsontext.Value `json:"messages,omitzero"`
	Language  string           `json:"language,omitzero"`
	// The fields of an MCP or LSP request. Action is the MCP or LSP action
	// name. ToolArguments is the JSON object of a tool call or prompt get.
	Action         string         `json:"action,omitzero"`
	Tool           *string        `json:"tool,omitzero"`
	ToolArguments  jsontext.Value `json:"tool_arguments,omitzero"`
	ExpectedSchema jsontext.Value `json:"expected_schema,omitzero"`
	URI            string         `json:"uri,omitzero"`
	Prompt         string         `json:"prompt,omitzero"`
	Line           uint32         `json:"line,omitzero"`
	Character      uint32         `json:"character,omitzero"`
	NewName        string         `json:"new_name,omitzero"`
	// ReadRanges are all the ranges of this file version. A match can be in
	// any one of them. ReadStart and ReadEnd then do not count.
	ReadRanges []ReadRange `json:"read_ranges,omitzero"`
}

// ReadRequest asks for a fingerprint, or for a text window when it has both an
// offset and a limit.
type ReadRequest struct {
	Path   string `json:"path"`
	Offset *int   `json:"offset,omitzero"`
	Limit  *int   `json:"limit,omitzero"`
}

// ReadBatchEntry answers one request of a batch.
type ReadBatchEntry struct {
	Hash    string `json:"hash,omitzero"`
	Version string `json:"version,omitzero"`
	Start   *int   `json:"start,omitzero"`
	End     *int   `json:"end,omitzero"`
	Error   string `json:"error,omitzero"`
	Denied  bool   `json:"denied,omitzero"`
}

// MaxReadBatch is the largest number of requests in one batch.
const MaxReadBatch = 256

// Isolation states what an environment separates from the host.
type Isolation struct {
	Backend    string `json:"backend"`
	Filesystem bool   `json:"filesystem"`
	Network    bool   `json:"network"`
}

// Environment runs operations with one profile. Call Shutdown to remove its
// private directories.
type Environment interface {
	Isolation() Isolation
	Workspace() string
	// CaptureDirectory gives the host and inside paths of the output files.
	CaptureDirectory() (host, inside string)
	Quota() QuotaReport
	Execute(ctx context.Context, operation Operation) (Output, error)
	CodeSession(runtime Runtime) (CodeSession, error)
	Shutdown() error
}

// Backend creates environments.
type Backend interface {
	Name() string
	Create(ctx context.Context, profile Profile) (Environment, error)
}

// SelectBackend returns the named backend. The worker program is next to this
// program. An unknown name never selects another backend.
func SelectBackend(name string) (Backend, error) {
	program, err := os.Executable()
	if err != nil {
		return nil, err
	}
	return SelectBackendWithWorker(name, filepath.Join(filepath.Dir(program), "spore-worker"))
}

// SelectBackendWithWorker is SelectBackend with another worker program.
func SelectBackendWithWorker(name, worker string) (Backend, error) {
	switch name {
	case "none":
		return &DirectBackend{Worker: worker}, nil
	case "bubblewrap":
		return NewBubblewrapBackend(worker), nil
	}
	return nil, denied("execution backend " + quote(name) + " is not available; no fallback was selected")
}
