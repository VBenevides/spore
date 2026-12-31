//go:build !linux

package tui

import (
	"errors"
	"os"
	"strconv"
	"syscall"
)

func openNoFollow(path string) (int, error) {
	info, e := os.Lstat(path)
	if e != nil {
		return -1, e
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
		return -1, syscall.ELOOP
	}
	file, e := os.Open(path)
	if e != nil {
		return -1, e
	}
	fd := int(file.Fd())
	// The descriptor stays open through os.NewFile in the caller.
	if e = syscall.Dup(fd); e != nil {
		_ = file.Close()
		return -1, e
	}
	_ = file.Close()
	return fd, nil
}
func openTemporary(path string) (int, error) {
	file, e := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if e != nil {
		return -1, e
	}
	fd, e := syscall.Dup(int(file.Fd()))
	if e != nil {
		_ = file.Close()
		return -1, errors.New("temporary descriptor duplication failed")
	}
	_ = file.Close()
	return fd, nil
}
func createOwnerOnlyDirectory(path string) error { return os.MkdirAll(path, 0o700) }
func stringPID() string                          { return strconv.Itoa(os.Getpid()) }
func u64String(n uint64) string                  { return strconv.FormatUint(n, 10) }
