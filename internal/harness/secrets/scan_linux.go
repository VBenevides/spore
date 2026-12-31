package secrets

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"
)

const (
	maxEntries     = 200_000
	maxDepth       = 32
	maxFiles       = 256
	maxFileBytes   = 256 << 10
	maxSourceBytes = 4 << 20
	// Unchanged files are read again after this time.
	reuseLimit = 30 * time.Second
	// A file that changed this recently can change again within one timestamp
	// tick, so its stamp is not trusted.
	settle = time.Second
)

type stamp struct {
	device, inode    uint64
	mode             uint32
	length           int64
	modified, change syscall.Timespec
}

// refusedAt names the path that stopped discovery, never a value.
func refusedAt(path, reason string) error {
	return fmt.Errorf("%w (%s: %s)", errRefused, reason, path)
}

// maySkip reports whether an entry can be left out: it went away, or its
// permissions already keep its text from this user.
func maySkip(err error, known bool, owner, mode, user uint32) bool {
	switch {
	case errors.Is(err, fs.ErrNotExist):
		return true
	case errors.Is(err, fs.ErrPermission):
		return known && (owner != user || mode&0o777 == 0)
	}
	return false
}

type scan struct {
	collector
	entries, files int
	bytes, reads   int
	excluded       string
	// walking is the root of the current walk.
	walking     string
	known, seen map[string]seenFile
}

// folders reads the workspace and then the other roots, which are folders or
// secret files. A failure in one of them does not stop the others.
func (s *scan) folders(workspace string, roots []string) error {
	first, err := resolve(workspace)
	if err != nil {
		return refusedAt(workspace, "cannot resolve workspace")
	}
	s.roots = []string{first}
	var files []string
	for _, root := range roots {
		resolved, err := resolve(root)
		if err != nil {
			continue // it is absent
		}
		info, err := os.Stat(resolved)
		switch {
		case err != nil:
		case info.IsDir() && !slices.Contains(s.roots, resolved):
			s.roots = append(s.roots, resolved)
		case info.Mode().IsRegular() && formatOf(root) != notSecret:
			// The name of the link gives the format.
			files = append(files, root)
		}
	}
	var failure error
	for _, root := range s.roots {
		s.entries = 0
		if err := s.folder(root); failure == nil {
			failure = err
		}
	}
	for _, path := range files {
		if err := s.single(path); failure == nil {
			failure = err
		}
	}
	return failure
}

func resolve(path string) (string, error) {
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return "", err
	}
	return filepath.Abs(resolved)
}

// closeScanned releases a scanned file or folder. A failure stops discovery
// only when nothing else did, so the first reason is kept.
func closeScanned(file *os.File, path string, result *error) {
	if err := file.Close(); err != nil && *result == nil {
		*result = refusedAt(path, "cannot close")
	}
}

// single reads a secret file that is given by its path.
func (s *scan) single(path string) (result error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil // the filter cannot read it, so it has no value to hide
	}
	defer closeScanned(file, path, &result)
	return s.file(file, path, formatOf(path))
}

func (s *scan) folder(root string) (result error) {
	if root == s.excluded {
		return nil
	}
	directory, err := os.OpenFile(root, os.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return refusedAt(root, "cannot open folder")
	}
	defer closeScanned(directory, root, &result)
	s.walking = root
	return s.directory(directory, root, 0)
}

// file reads one secret file, or reuses a recent read of the same file. Only a
// dotenv file can stop discovery: a file of another kind is left out.
func (s *scan) file(file *os.File, path string, kind format) error {
	required := kind == dotenv || kind == template
	refused := func(reason string) error {
		if required {
			return refusedAt(path, reason)
		}
		return nil
	}
	var st syscall.Stat_t
	if err := syscall.Fstat(int(file.Fd()), &st); err != nil {
		return refused("cannot inspect")
	}
	if required {
		s.files++
	}
	if required && s.files > maxFiles || st.Mode&syscall.S_IFMT != syscall.S_IFREG || st.Size > maxFileBytes {
		return refused("dotenv file limit")
	}
	current := stamp{uint64(st.Dev), st.Ino, st.Mode, st.Size, st.Mtim, st.Ctim}
	if known, ok := s.known[path]; ok && known.stamp == current && time.Since(known.read) < reuseLimit {
		if required {
			if s.bytes += int(st.Size); s.bytes > maxSourceBytes {
				return refused("dotenv size limit")
			}
		}
		s.seen[path] = known
		return nil
	}
	s.reads++
	data, err := io.ReadAll(io.LimitReader(file, maxFileBytes+1))
	if err != nil {
		return refused("cannot read")
	}
	if required {
		s.bytes += len(data)
	}
	if len(data) > maxFileBytes || required && s.bytes > maxSourceBytes {
		return refused("dotenv size limit")
	}
	if !utf8.Valid(data) {
		return refused("not UTF-8")
	}
	switch kind {
	case dotenv:
		err = parseEnv(string(data), s.values, s.extra)
	case template:
		err = parseEnv(string(data), s.values, nil)
	default:
		err = s.collect(kind, string(data))
	}
	s.rememberSource(kind)
	if err != nil {
		return refused("invalid dotenv file")
	}
	if time.Since(time.Unix(st.Ctim.Unix())) >= settle {
		s.seen[path] = seenFile{current, time.Now()}
	}
	return nil
}

// imageLayers reports container image stores. Their files come from images.
func imageLayers(name, path string) bool {
	if strings.HasPrefix(name, "io.containerd.") {
		return true
	}
	info, err := os.Stat(path + "/l")
	return name == "overlay2" && err == nil && info.IsDir()
}

func (s *scan) directory(directory *os.File, path string, depth int) error {
	entries, err := directory.ReadDir(-1)
	if err != nil {
		return refusedAt(path, "cannot list directory")
	}
	for _, entry := range entries {
		if s.entries++; s.entries > maxEntries {
			return refusedAt(path, "too many entries")
		}
		name := entry.Name()
		child := filepath.Join(path, name)
		if child == s.excluded || entry.Type()&fs.ModeSymlink != 0 {
			continue
		}
		// A root inside another root is read once.
		if entry.IsDir() && child != s.walking && slices.Contains(s.roots, child) {
			continue
		}
		flags := syscall.O_RDONLY | syscall.O_NOFOLLOW | syscall.O_NONBLOCK | syscall.O_CLOEXEC
		if entry.IsDir() {
			switch name {
			case ".git", ".spore", "node_modules", "target", ".venv", "venv", "__pycache__":
				continue
			}
			if imageLayers(name, child) {
				continue
			}
			if depth >= maxDepth {
				return refusedAt(child, "directory nesting is too deep")
			}
			flags |= syscall.O_DIRECTORY
		} else if !entry.Type().IsRegular() || formatOf(child) == notSecret {
			continue
		}
		if err := s.child(directory, name, child, flags, depth); err != nil {
			return err
		}
	}
	return nil
}

// child opens an entry relative to the held directory, so a rename or a symlink
// swap cannot leave the workspace.
func (s *scan) child(directory *os.File, name, child string, flags, depth int) (result error) {
	parent := int(directory.Fd())
	fd, err := syscall.Openat(parent, name, flags, 0)
	held := "/proc/self/fd/" + strconv.Itoa(parent) + "/" + name
	if err != nil {
		var st syscall.Stat_t
		known := syscall.Lstat(held, &st) == nil
		if maySkip(err, known, st.Uid, st.Mode, uint32(os.Geteuid())) {
			return nil
		}
		if kind := formatOf(child); flags&syscall.O_DIRECTORY == 0 && kind != dotenv && kind != template {
			return nil
		}
		return refusedAt(child, "cannot open")
	}
	file := os.NewFile(uintptr(fd), held)
	defer closeScanned(file, child, &result)
	if flags&syscall.O_DIRECTORY != 0 {
		return s.directory(file, child, depth+1)
	}
	return s.file(file, child, formatOf(child))
}
