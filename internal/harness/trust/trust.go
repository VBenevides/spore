// Package trust holds host-selected approvals of project command
// configuration. An approval permits reading one exact file. It is not an
// execution grant.
package trust

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const configLimit = 64 << 10

// Approval binds one configuration file of one project to its hash.
type Approval struct {
	protocol.Closed
	ProjectRoot   string `json:"project_root"`
	Configuration string `json:"configuration"`
	SHA256        string `json:"sha256"`
}

// Validate checks the form of an approval.
func (a Approval) Validate() error {
	lowerHex := len(a.SHA256) == 64 && strings.Trim(a.SHA256, "0123456789abcdef") == ""
	if !filepath.IsAbs(a.ProjectRoot) || slices.Contains(strings.Split(a.ProjectRoot, "/"), "..") ||
		!relativePath(a.Configuration) || !lowerHex {
		return errors.New("project trust requires an absolute root, relative config path, and lowercase SHA-256")
	}
	return nil
}

// relativePath accepts only a relative path with plain names.
func relativePath(path string) bool {
	if path == "" || filepath.IsAbs(path) {
		return false
	}
	first := true
	for _, part := range strings.Split(path, "/") {
		// A repeated or final separator and an inner "." change nothing.
		if part == ".." || part == "." && first {
			return false
		}
		first = first && part == ""
	}
	return true
}

type deniedError string

func (e deniedError) Error() string        { return string(e) }
func (e deniedError) Is(target error) bool { return target == fs.ErrPermission }

// ApprovedCommand is an immutable command from an approved snapshot. Only the
// trust gate constructs it.
type ApprovedCommand struct {
	projectRoot, program, digest string
	arguments                    []string
}

// ProjectRoot is the resolved project directory.
func (c ApprovedCommand) ProjectRoot() string { return c.projectRoot }

// Program is the absolute executable.
func (c ApprovedCommand) Program() string { return c.program }

// Arguments returns a copy of the arguments.
func (c ApprovedCommand) Arguments() []string { return slices.Clone(c.arguments) }

// ConfigurationSHA256 is the hash of the approved file.
func (c ApprovedCommand) ConfigurationSHA256() string { return c.digest }

type command struct {
	protocol.Closed
	Program   string   `json:"program"`
	Arguments []string `json:"arguments" wire:"default"`
}

type projectCommands struct {
	protocol.Closed
	LSP        map[string]command `json:"lsp" wire:"default"`
	MCP        map[string]command `json:"mcp" wire:"default"`
	Checks     map[string]command `json:"checks" wire:"default"`
	Extensions map[string]command `json:"extensions" wire:"default"`
	Debug      map[string]command `json:"debug" wire:"default"`
	// Browser belonged to a removed tool. It stays so that old files load.
	Browser map[string]command `json:"browser" wire:"default"`
}

// Command reads and verifies the current file for every lookup. It starts no
// process. The caller still applies execution, network, and sandbox policy.
func Command(project, configuration string, approvals []Approval, family, name string) (ApprovedCommand, error) {
	var none ApprovedCommand
	if name == "" || len(name) > 128 {
		return none, deniedError("invalid project command identity")
	}
	root, data, digest, err := ApprovedBytes(project, configuration, approvals)
	if err != nil {
		return none, err
	}
	var config projectCommands
	if !utf8.Valid(data) || protocol.Decode(data, &config) != nil {
		return none, errors.New("invalid approved project command configuration")
	}
	families := map[string]map[string]command{"lsp": config.LSP, "mcp": config.MCP, "checks": config.Checks,
		"extensions": config.Extensions, "debug": config.Debug}
	commands, ok := families[family]
	if !ok {
		return none, deniedError("unsupported project command family")
	}
	found, ok := commands[name]
	if !ok {
		return none, deniedError("command is absent from approved configuration")
	}
	bounded := func(text string) bool { return len(text) <= 4096 && !strings.ContainsRune(text, 0) }
	if !filepath.IsAbs(found.Program) || !bounded(found.Program) ||
		slices.Contains(strings.Split(found.Program, "/"), "..") || len(found.Arguments) > 128 ||
		slices.ContainsFunc(found.Arguments, func(a string) bool { return !bounded(a) }) {
		return none, deniedError("approved command requires an absolute executable and bounded arguments")
	}
	return ApprovedCommand{root, found.Program, digest, found.Arguments}, nil
}

// ApprovedBytes returns the content of a reviewed file and its project root.
func ApprovedBytes(project, configuration string, approvals []Approval) (root string, data []byte, digest string, err error) {
	fail := func(err error) (string, []byte, string, error) { return "", nil, "", err }
	if !relativePath(configuration) || len(approvals) > 64 {
		return fail(deniedError("invalid trusted project file identity"))
	}
	if root, err = filepath.EvalSymlinks(project); err == nil {
		root, err = filepath.Abs(root)
	}
	if err != nil {
		return fail(err)
	}
	var matching []Approval
	for _, approval := range approvals {
		if filepath.Clean(approval.ProjectRoot) == root && filepath.Clean(approval.Configuration) == filepath.Clean(configuration) {
			matching = append(matching, approval)
		}
	}
	if len(matching) == 0 {
		return fail(deniedError("project command configuration is not trusted; add a reviewed hash to the explicitly selected host configuration"))
	}
	if err := matching[0].Validate(); err != nil {
		return fail(deniedError(err.Error()))
	}
	if len(matching) > 1 {
		return fail(deniedError("duplicate project trust approvals"))
	}
	// os.Root keeps every step inside the project, also during a rename.
	directory, err := os.OpenRoot(root)
	if err != nil {
		return fail(err)
	}
	defer func() {
		if closeErr := directory.Close(); closeErr != nil {
			root, data, digest, err = fail(errors.Join(err, closeErr))
		}
	}()
	path := ""
	for _, part := range strings.Split(filepath.Clean(configuration), "/") {
		path = filepath.Join(path, part)
		info, err := directory.Lstat(path)
		if err != nil {
			return fail(err)
		}
		if info.Mode()&fs.ModeSymlink != 0 {
			return fail(deniedError("project command configuration cannot use symlinks"))
		}
	}
	file, err := directory.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return fail(err)
	}
	defer func() {
		if closeErr := file.Close(); closeErr != nil {
			root, data, digest, err = fail(errors.Join(err, closeErr))
		}
	}()
	info, err := file.Stat()
	if err != nil {
		return fail(err)
	}
	if !info.Mode().IsRegular() || info.Size() > configLimit {
		return fail(deniedError("project command configuration must be a bounded regular file"))
	}
	if data, err = io.ReadAll(io.LimitReader(file, configLimit+1)); err != nil {
		return fail(err)
	}
	if len(data) > configLimit {
		return fail(deniedError("project command configuration exceeds 64 KiB"))
	}
	sum := sha256.Sum256(data)
	if digest = hex.EncodeToString(sum[:]); digest != matching[0].SHA256 {
		return fail(deniedError("project command configuration changed; review and approve its new hash"))
	}
	return root, data, digest, nil
}
