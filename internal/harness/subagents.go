package harness

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"

	"golang.org/x/sys/unix"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

// Isolated workspace copies for bounded subagents. A child change reaches the
// parent only through an explicit apply that detects concurrent parent edits.

const (
	maxCopyFiles  = 2_000
	maxCopyBytes  = 64 << 20
	maxApplyFiles = 64

	agentRetention  = 7 * 24 * time.Hour
	maxSweepEntries = 20_000
)

// Names that are never copied into a child workspace.
var secretNames = []string{
	".env", ".netrc", ".npmrc", ".pgpass", ".aws", ".ssh", ".gnupg", ".git",
	"id_rsa", "id_ed25519", "credentials", "auth.json",
}

func secretName(name string) bool {
	lower := strings.ToLower(name)
	return slices.Contains(secretNames, lower) ||
		strings.HasPrefix(lower, ".env.") || strings.HasSuffix(lower, ".pem") ||
		strings.HasSuffix(lower, ".key") || strings.HasSuffix(lower, ".p12") ||
		strings.HasPrefix(lower, "id_rsa") || strings.HasPrefix(lower, "id_ed25519") ||
		lower == "goal.json" || lower == "models.json" || lower == "settings.json"
}

// Build output and host audit history are not child source inputs.
func generatedDirectory(name string) bool {
	return name == "target" || name == "node_modules" || name == ".agent-work"
}

// agentChange is one difference between a child copy and its base.
type agentChange struct {
	Path   string  `json:"path"` // workspace-relative, with forward slashes
	Kind   string  `json:"kind"` // added, modified or deleted
	Digest *string `json:"digest"`
}

func equalChanges(a, b []agentChange) bool {
	return slices.EqualFunc(a, b, func(x, y agentChange) bool {
		return x.Path == y.Path && x.Kind == y.Kind &&
			(x.Digest == nil) == (y.Digest == nil) && (x.Digest == nil || *x.Digest == *y.Digest)
	})
}

// subagent is one isolated copy of the parent workspace plus the digests that
// it started from.
type subagent struct {
	id      string
	root    string
	base    map[string]string
	applied bool
}

func newAgentID() string {
	var random [8]byte
	rand.Read(random[:])
	return "agent-" + hex.EncodeToString(random[:])
}

func realDirectory(path string) bool {
	info, err := os.Lstat(path)
	return err == nil && info.IsDir()
}

func makeAgentDirectory(path string) error {
	if err := os.MkdirAll(path, 0o700); err != nil {
		return err
	}
	if !realDirectory(path) {
		return errors.New("subagent directory must be a real directory")
	}
	return nil
}

// openRegular opens a regular file and never follows a final symbolic link.
func openRegular(path string) (*os.File, os.FileInfo, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, nil, err
	}
	info, err := file.Stat()
	if err == nil && !info.Mode().IsRegular() {
		err = errors.New("not a regular file")
	}
	if err != nil {
		cleanup.Close(file)
		return nil, nil, err
	}
	return file, info, nil
}

func digestReader(reader io.Reader) (string, error) {
	hash := sha256.New()
	if _, err := io.Copy(hash, reader); err != nil {
		return "", err
	}
	return hex.EncodeToString(hash.Sum(nil)), nil
}

// copyFile copies or reflinks a file and returns the digest of the copy.
func copyFile(source, target string, limit int64) (string, int64, error) {
	input, info, err := openRegular(source)
	if err != nil {
		return "", 0, err
	}
	defer cleanup.Close(input)
	output, err := os.OpenFile(target, os.O_RDWR|os.O_CREATE|os.O_EXCL, info.Mode().Perm()|0o600)
	if err != nil {
		return "", 0, err
	}
	defer cleanup.Close(output)
	// A reflink shares the data extents, so a large copy costs almost no I/O.
	if unix.IoctlFileClone(int(output.Fd()), int(input.Fd())) != nil {
		if _, err := io.Copy(output, io.LimitReader(input, limit+1)); err != nil {
			return "", 0, err
		}
	}
	size, err := output.Seek(0, io.SeekEnd)
	if err != nil {
		return "", 0, err
	}
	if _, err := output.Seek(0, io.SeekStart); err != nil {
		return "", 0, err
	}
	digest, err := digestReader(output)
	return digest, size, err
}

// relativePath gives the slash-separated path of a workspace entry.
func relativePath(root, path string) (string, error) {
	relative, err := filepath.Rel(root, path)
	if err != nil || !filepath.IsLocal(relative) || relative == "." || !utf8.ValidString(relative) {
		return "", errors.New("path contains an unsupported component")
	}
	return filepath.ToSlash(relative), nil
}

var errCopyLimits = errors.New("workspace exceeds the subagent copy limits; reduce the workspace")

// prepareSubagent copies the regular files of parent into a private directory
// and records their digests. Secret-like names, symbolic links and special
// files are skipped. A workspace over the copy limits leaves no copy.
func prepareSubagent(stateDir, parent string) (*subagent, error) {
	parent, err := filepath.EvalSymlinks(parent)
	if err != nil {
		return nil, err
	}
	if !realDirectory(parent) {
		return nil, errors.New("parent workspace is not a directory")
	}
	agents := filepath.Join(stateDir, "agents")
	if err := makeAgentDirectory(agents); err != nil {
		return nil, err
	}
	child := &subagent{id: newAgentID(), base: map[string]string{}}
	child.root = filepath.Join(agents, child.id)
	if err := makeAgentDirectory(child.root); err != nil {
		return nil, err
	}
	// The state directory can be inside the workspace. Never copy copies.
	own, err := filepath.EvalSymlinks(agents)
	if err != nil {
		return nil, err
	}
	var total int64
	err = sandbox.WalkUnignored(parent, func(path string, entry fs.DirEntry) (bool, error) {
		name := entry.Name()
		if secretName(name) || !utf8.ValidString(name) || path == own ||
			entry.IsDir() && generatedDirectory(name) {
			return false, nil
		}
		if entry.IsDir() {
			return true, nil
		}
		if !entry.Type().IsRegular() {
			return false, nil
		}
		relative, err := relativePath(parent, path)
		if err != nil {
			return false, err
		}
		if len(child.base) >= maxCopyFiles {
			return false, errCopyLimits
		}
		target := filepath.Join(child.root, relative)
		if err := makeAgentDirectory(filepath.Dir(target)); err != nil {
			return false, err
		}
		digest, size, err := copyFile(path, target, maxCopyBytes-total)
		if err != nil {
			return false, err
		}
		if total += size; total > maxCopyBytes {
			return false, errCopyLimits
		}
		child.base[relative] = digest
		return false, nil
	})
	if err != nil {
		cleanup.RemoveAll(child.root)
		return nil, err
	}
	return child, nil
}

// currentDigests reads every regular file of the child copy. A symbolic link is
// refused.
func (s *subagent) currentDigests() (map[string]string, error) {
	if !realDirectory(s.root) {
		return nil, errors.New("subagent workspace was removed")
	}
	current := map[string]string{}
	err := filepath.WalkDir(s.root, func(path string, entry fs.DirEntry, err error) error {
		switch {
		case err != nil:
			return err
		case path == s.root:
			return nil
		case entry.Type()&fs.ModeSymlink != 0:
			return errors.New("subagent workspace contains a symbolic link")
		case entry.IsDir():
			if generatedDirectory(entry.Name()) {
				return fs.SkipDir
			}
			return nil
		case !entry.Type().IsRegular():
			return nil
		}
		relative, err := relativePath(s.root, path)
		if err != nil {
			return err
		}
		file, _, err := openRegular(path)
		if err != nil {
			return err
		}
		defer cleanup.Close(file)
		current[relative], err = digestReader(file)
		return err
	})
	return current, err
}

// changed lists the differences between the copy and its base, by path.
func (s *subagent) changed() ([]agentChange, error) {
	current, err := s.currentDigests()
	if err != nil {
		return nil, err
	}
	changes := []agentChange{}
	for path, digest := range current {
		base, ok := s.base[path]
		if ok && base == digest {
			continue
		}
		kind := "added"
		if ok {
			kind = "modified"
		}
		changes = append(changes, agentChange{path, kind, &digest})
	}
	for path := range maps.Keys(s.base) {
		if _, ok := current[path]; !ok {
			changes = append(changes, agentChange{Path: path, Kind: "deleted"})
		}
	}
	slices.SortFunc(changes, func(a, b agentChange) int { return strings.Compare(a.Path, b.Path) })
	return changes, nil
}

// checkTarget refuses a change that the parent cannot take safely.
func (s *subagent) checkTarget(parent *os.Root, change agentChange, deny *policy.DenyMatcher) error {
	parts := strings.Split(change.Path, "/")
	// The copy holds no such name, so the child made it. It could install a Git
	// hook or replace a credential file.
	if slices.ContainsFunc(parts, secretName) {
		return fmt.Errorf("apply refuses the protected path %s", change.Path)
	}
	if deny != nil {
		path := filepath.Join(parent.Name(), change.Path)
		if _, denied := deny.Check(path, policy.Write); denied {
			return fmt.Errorf("apply refuses the denied path %s", change.Path)
		}
	}
	for i := 1; i < len(parts); i++ {
		info, err := parent.Lstat(strings.Join(parts[:i], "/"))
		if errors.Is(err, fs.ErrNotExist) {
			break
		}
		if err != nil {
			return err
		}
		if !info.IsDir() {
			return errors.New("parent target directory is a symbolic link or a file")
		}
	}
	base, known := s.base[change.Path]
	info, err := parent.Lstat(change.Path)
	switch {
	case errors.Is(err, fs.ErrNotExist):
		if known {
			return errors.New("parent file was removed after the subagent started; review is required")
		}
		return nil
	case err != nil:
		return err
	case info.Mode()&fs.ModeSymlink != 0:
		return errors.New("parent target is a symbolic link")
	case !known:
		return errors.New("parent gained a file that the subagent did not start from")
	case !info.Mode().IsRegular():
		return errors.New("parent target is not a regular file")
	}
	file, err := parent.OpenFile(change.Path, os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		return err
	}
	defer cleanup.Close(file)
	digest, err := digestReader(file)
	if err != nil {
		return err
	}
	if digest != base {
		return errors.New("parent file changed after the subagent started; review is required")
	}
	return nil
}

type stagedFile struct{ temporary, target string }

// stageChange copies one change to a neighbour file. The parent file changes
// only when the caller renames the neighbour into place.
func (s *subagent) stageChange(parent *os.Root, change agentChange) (stagedFile, error) {
	staged := stagedFile{target: change.Path}
	directory := filepath.Dir(change.Path)
	if err := parent.MkdirAll(directory, 0o700); err != nil {
		return staged, err
	}
	input, _, err := openRegular(filepath.Join(s.root, change.Path))
	if err != nil {
		return staged, err
	}
	defer cleanup.Close(input)
	staged.temporary = filepath.Join(directory, ".spore-apply-"+newAgentID())
	// A new file follows the umask. A replaced file keeps its permissions.
	output, err := parent.OpenFile(staged.temporary, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o666)
	if err != nil {
		return staged, err
	}
	defer cleanup.Close(output)
	if info, statErr := parent.Lstat(change.Path); statErr == nil {
		err = output.Chmod(info.Mode().Perm())
	}
	if err == nil {
		_, err = io.Copy(output, input)
	}
	if err == nil {
		err = output.Sync()
	}
	if err != nil {
		cleanup.Report(parent.Remove(staged.temporary))
	}
	return staged, err
}

// apply writes every change or none. A parent edit after the copy refuses the
// whole apply. Every copy is staged before the first rename, so a copy failure
// leaves the parent unchanged. A rename that still fails can leave earlier
// renames applied.
func (s *subagent) apply(parent string, deny *policy.DenyMatcher) ([]agentChange, error) {
	if s.applied {
		return nil, errors.New("subagent changes were already applied")
	}
	changes, err := s.changed()
	if err != nil {
		return nil, err
	}
	if len(changes) == 0 {
		return nil, errors.New("subagent produced no changes")
	}
	if len(changes) > maxApplyFiles {
		return nil, errors.New("subagent produced more changes than one apply accepts")
	}
	if parent, err = filepath.EvalSymlinks(parent); err != nil {
		return nil, err
	}
	root, err := os.OpenRoot(parent)
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(root)
	for _, change := range changes {
		if err := s.checkTarget(root, change, deny); err != nil {
			return nil, err
		}
	}
	var staged []stagedFile
	// A renamed neighbour no longer exists, so removal is harmless.
	defer func() {
		for _, file := range staged {
			cleanup.Report(root.Remove(file.temporary))
		}
	}()
	for _, change := range changes {
		if change.Kind == "deleted" {
			continue
		}
		file, err := s.stageChange(root, change)
		if err != nil {
			return nil, err
		}
		staged = append(staged, file)
	}
	for _, file := range staged {
		if err := root.Rename(file.temporary, file.target); err != nil {
			return nil, err
		}
	}
	// Delete after the writes, so a failed copy keeps every old file.
	directories := map[string]bool{}
	for _, change := range changes {
		if change.Kind == "deleted" {
			if err := root.Remove(change.Path); err != nil && !errors.Is(err, fs.ErrNotExist) {
				return nil, err
			}
		}
		directories[filepath.Dir(change.Path)] = true
	}
	for directory := range directories {
		file, err := root.Open(directory)
		if err != nil {
			return nil, err
		}
		err = file.Sync()
		cleanup.Close(file)
		if err != nil {
			return nil, err
		}
	}
	s.applied = true
	return changes, s.record(changes)
}

// record writes a durable provenance record next to the copy.
func (s *subagent) record(applied []agentChange) error {
	data, err := json.Marshal(struct {
		Version   uint32            `json:"version"`
		ID        string            `json:"id"`
		CreatedAt int64             `json:"created_at"`
		Base      map[string]string `json:"base"`
		Applied   []agentChange     `json:"applied"`
	}{1, s.id, time.Now().Unix(), s.base, applied}, json.Deterministic(true))
	if err != nil {
		return errors.New("subagent provenance serialization failed")
	}
	return replaceFileDurably(filepath.Join(s.root, "result.json"), data)
}

// replaceFileDurably replaces a file with an owner-only file in one rename.
func replaceFileDurably(path string, data []byte) error {
	directory := filepath.Dir(path)
	temporary, err := os.CreateTemp(directory, ".tmp-*")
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
	if err := os.Rename(temporary.Name(), path); err != nil {
		return err
	}
	return syncDirectory(directory)
}

// discard removes the child copy.
func (s *subagent) discard() error { return os.RemoveAll(s.root) }

func agentName(name string) bool {
	digits, ok := strings.CutPrefix(name, "agent-")
	return ok && len(digits) == 16 && strings.Trim(digits, "0123456789abcdef") == ""
}

// newestActivity is the newest modification time below a copy. A copy that
// exceeds the walk bound or cannot be read counts as new, so it is kept.
func newestActivity(root string, now time.Time) time.Time {
	var newest time.Time
	seen := 0
	err := filepath.WalkDir(root, func(_ string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if seen++; seen > maxSweepEntries+1 {
			return errors.New("too many entries")
		}
		info, err := entry.Info()
		if err != nil {
			return err
		}
		if info.ModTime().After(newest) {
			newest = info.ModTime()
		}
		return nil
	})
	if err != nil {
		return now
	}
	return newest
}

// sweepAgents removes copies and evidence that are at least agentRetention old.
// Protected ids belong to live or unapplied work. Only well-formed names that
// are real directories or regular files are touched. It returns the removed
// names.
func sweepAgents(stateDir string, protected map[string]bool, now time.Time) []string {
	var removed []string
	remove := func(path, name string) {
		if os.RemoveAll(path) == nil {
			removed = append(removed, name)
		}
	}
	agents := filepath.Join(stateDir, "agents")
	if realDirectory(agents) {
		entries, _ := os.ReadDir(agents)
		for _, entry := range entries {
			name, path := entry.Name(), filepath.Join(agents, entry.Name())
			if agentName(name) && !protected[name] && entry.IsDir() &&
				now.Sub(newestActivity(path, now)) >= agentRetention {
				remove(path, name)
			}
		}
	}
	evidence := filepath.Join(stateDir, "delegation")
	if !realDirectory(evidence) {
		return removed
	}
	sessions, _ := os.ReadDir(evidence)
	for _, session := range sessions {
		if !session.IsDir() {
			continue
		}
		directory := filepath.Join(evidence, session.Name())
		files, _ := os.ReadDir(directory)
		for _, file := range files {
			name := file.Name()
			stem, ok := strings.CutSuffix(name, ".jsonl")
			if !ok {
				stem, ok = strings.CutSuffix(name, ".json")
			}
			if !ok || !agentName(stem) || protected[stem] || !file.Type().IsRegular() {
				continue
			}
			if info, err := file.Info(); err == nil && now.Sub(info.ModTime()) >= agentRetention {
				remove(filepath.Join(directory, name), name)
			}
		}
	}
	return removed
}
