package policy

import (
	"errors"
	"fmt"
	"slices"
	"strings"
	"syscall"
)

// Inspection is a fixed read-only host query. The execution backend runs it.
type Inspection struct {
	Kind string
	Path string // list_dir
	Unit string // systemctl_status
}

const (
	maxInspectionTimeoutMillis = 120_000
	maxListDirPath             = 1024
	maxSystemctlUnit           = 256
)

// ListDirRoots are the only directories that list_dir can read.
var ListDirRoots = []string{"/etc", "/proc", "/sys", "/var/log", "/usr", "/opt", "/srv"}

// ClassifyInspection maps a command to a read-only query.
func ClassifyInspection(command string) (Inspection, bool) {
	switch command {
	case "pwd":
		return Inspection{Kind: "pwd"}, true
	case "git status --short":
		return Inspection{Kind: "git_status"}, true
	case "git diff --stat":
		return Inspection{Kind: "git_diff_stat"}, true
	}
	return Inspection{}, false
}

// ValidateListDirPath checks a list_dir path.
func ValidateListDirPath(path string) error {
	switch {
	case path == "":
		return errors.New("path must not be empty")
	case len(path) > maxListDirPath:
		return fmt.Errorf("path is %d bytes; the maximum is %d", len(path), maxListDirPath)
	case strings.ContainsRune(path, 0):
		return errors.New("path must not contain NUL")
	case !strings.HasPrefix(path, "/"):
		return errors.New("path must be absolute")
	case slices.Contains(components(path), ".."):
		return errors.New("path must not contain .. components")
	case !slices.ContainsFunc(ListDirRoots, func(root string) bool { return path == root || strings.HasPrefix(path, root+"/") }):
		return fmt.Errorf("path must be inside one of: %s", strings.Join(ListDirRoots, ", "))
	}
	return nil
}

// ValidateSystemctlUnit checks a unit name.
func ValidateSystemctlUnit(unit string) error {
	switch {
	case unit == "":
		return errors.New("unit must not be empty")
	case len(unit) > maxSystemctlUnit:
		return fmt.Errorf("unit is %d bytes; the maximum is %d", len(unit), maxSystemctlUnit)
	case strings.ContainsFunc(unit, func(c rune) bool { return !isASCIIAlnum(c) && !strings.ContainsRune("_.@-:", c) }):
		return errors.New("unit may contain only ASCII letters, digits, and _ . @ : -")
	}
	return nil
}

// OpenListDirectory opens a directory without following any symbolic link, so
// a path swap after validation cannot leave the allowed roots.
func OpenListDirectory(path string) (int, error) {
	const flags = syscall.O_RDONLY | syscall.O_DIRECTORY | syscall.O_NOFOLLOW | syscall.O_CLOEXEC
	directory, err := syscall.Open("/", flags, 0)
	if err != nil {
		return -1, err
	}
	for _, name := range components(path) {
		if name == "/" || name == "." {
			continue
		}
		if name == ".." {
			return -1, errors.Join(syscall.EINVAL, syscall.Close(directory))
		}
		next, err := syscall.Openat(directory, name, flags, 0)
		closeErr := syscall.Close(directory)
		if err != nil {
			return -1, errors.Join(err, closeErr)
		}
		if closeErr != nil {
			return -1, errors.Join(closeErr, syscall.Close(next))
		}
		directory = next
	}
	return directory, nil
}
