//go:build linux

package tui

import (
	"os"
	"strconv"

	"golang.org/x/sys/unix"
)

func openNoFollow(path string) (int, error) {
	return unix.Open(path, unix.O_RDONLY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
}
func openTemporary(path string) (int, error) {
	return unix.Open(path, unix.O_WRONLY|unix.O_CREAT|unix.O_EXCL|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0o600)
}
func createOwnerOnlyDirectory(path string) error {
	return os.MkdirAll(path, 0o700)
}
func stringPID() string { return strconv.Itoa(os.Getpid()) }
func u64String(n uint64) string {
	return strconv.FormatUint(n, 10)
}
