package sandbox

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"syscall"

	"golang.org/x/sys/unix"
)

const (
	privateTmpBase = "spore"
	// PrivateTmpPrefix begins the name of each session /tmp directory.
	PrivateTmpPrefix = "sandbox_"
	// HostTmpVariable replaces the host /tmp, for a test.
	HostTmpVariable = "SPORE_SANDBOX_HOST_TMP"
)

// HostTmp is the host directory that holds temporary files.
func HostTmp() string {
	if path := os.Getenv(HostTmpVariable); filepath.IsAbs(path) {
		return path
	}
	return "/tmp"
}

type filesystemKind int

const (
	kindUnknown filesystemKind = iota
	kindDisk
	kindRAM
)

func filesystemOf(path string) filesystemKind {
	var stat unix.Statfs_t
	if unix.Statfs(path, &stat) != nil {
		return kindUnknown
	}
	switch uint32(stat.Type) {
	case unix.TMPFS_MAGIC, unix.RAMFS_MAGIC:
		return kindRAM
	}
	return kindDisk
}

// ValidSessionID reports whether id is safe in a directory name.
func ValidSessionID(id string) bool {
	for _, b := range []byte(id) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '_' && b != '-' {
			return false
		}
	}
	return id != "" && len(id) <= 64
}

// placePrivateTmp selects the directory of the sandbox /tmp. A host /tmp that
// is in memory moves it below the state directory, with a notice.
func placePrivateTmp(hostTmp, stateTmp, id string, probe func(string) filesystemKind) (path, notice string, err error) {
	if !ValidSessionID(id) {
		return "", "", denied("session id is not valid for a private /tmp directory")
	}
	name := PrivateTmpPrefix + id
	switch probe(hostTmp) {
	case kindDisk:
		return filepath.Join(hostTmp, privateTmpBase, name), "", nil
	case kindRAM:
		notice = fmt.Sprintf("The host %s is in memory, so the sandbox /tmp lives in %s.", hostTmp, stateTmp)
	default:
		notice = fmt.Sprintf("The type of %s could not be read, so the sandbox /tmp lives in %s.", hostTmp, stateTmp)
	}
	return filepath.Join(stateTmp, name), notice, nil
}

// ownDirectory creates a directory, or accepts one that only this user can use.
func ownDirectory(path string) error {
	if err := os.Mkdir(path, 0o700); err != nil && !errors.Is(err, fs.ErrExist) {
		return denied(fmt.Sprintf("private /tmp directory %s cannot be created: %v", path, err))
	}
	var stat syscall.Stat_t
	if err := syscall.Lstat(path, &stat); err != nil {
		return err
	}
	switch {
	case stat.Mode&syscall.S_IFMT == syscall.S_IFLNK:
		return denied(fmt.Sprintf("private /tmp directory %s is a symbolic link", path))
	case stat.Mode&syscall.S_IFMT != syscall.S_IFDIR:
		return denied(fmt.Sprintf("private /tmp path %s is not a directory", path))
	case int(stat.Uid) != os.Geteuid():
		return denied(fmt.Sprintf("private /tmp directory %s belongs to another user", path))
	case stat.Mode&0o077 != 0:
		return denied(fmt.Sprintf("private /tmp directory %s is open to other users", path))
	}
	return nil
}

// ensurePrivateTmp creates the base and the session directory and claims it.
func ensurePrivateTmp(path string) error {
	parent := filepath.Dir(path)
	grand := filepath.Dir(parent)
	info, err := os.Stat(grand)
	if err != nil {
		return denied(fmt.Sprintf("private /tmp base %s is not usable: %v", grand, err))
	}
	if !info.IsDir() {
		return denied(fmt.Sprintf("private /tmp base %s is not a directory", grand))
	}
	if err := ownDirectory(parent); err != nil {
		return err
	}
	if err := ownDirectory(path); err != nil {
		return err
	}
	return ClaimScratch(path)
}
