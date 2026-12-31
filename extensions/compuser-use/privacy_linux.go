//go:build linux

package computeruse

import (
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"golang.org/x/sys/unix"

	"github.com/VBenevides/spore/internal/cleanup"
)

func privacyDenied() *EngineError { return Rejected(PermissionDenied) }
func ValidateOwner(owner, mode uint32) *EngineError {
	if owner != uint32(os.Geteuid()) || mode != 0o700 {
		return privacyDenied()
	}
	return nil
}
func ValidatePeerUID(actual, expected uint32) *EngineError {
	if actual != expected {
		return privacyDenied()
	}
	return nil
}

// PrivateDirectory is an existing owner-only runtime directory. Open traverses
// each component using descriptors, never following symlinks or parent steps.
// New operations recheck the pinned directory's owner and permissions.
// Call Close (normally with defer); resources do not depend on GC finalizers.
type PrivateDirectory struct {
	mu   sync.Mutex
	file *os.File
}

func OpenPrivateDirectory(path string) (*PrivateDirectory, *EngineError) {
	if path == "" {
		return nil, privacyDenied()
	}
	for _, part := range strings.Split(path, "/") {
		if part == ".." {
			return nil, privacyDenied()
		}
	}
	start := "."
	if filepath.IsAbs(path) {
		start = "/"
	}
	fd, err := unix.Open(start, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, privacyDenied()
	}
	for _, part := range strings.Split(path, "/") {
		if part == "" || part == "." {
			continue
		}
		next, e := unix.Openat(fd, part, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		cleanup.Report(unix.Close(fd))
		if e != nil {
			return nil, privacyDenied()
		}
		fd = next
	}
	var info unix.Stat_t
	if unix.Fstat(fd, &info) != nil || ValidateOwner(info.Uid, info.Mode&0o777) != nil {
		cleanup.Report(unix.Close(fd))
		return nil, privacyDenied()
	}
	return &PrivateDirectory{file: os.NewFile(uintptr(fd), "computer-use-runtime")}, nil
}
func (d *PrivateDirectory) Close() error {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.file == nil {
		return nil
	}
	e := d.file.Close()
	d.file = nil
	return e
}
func (d *PrivateDirectory) duplicate() (*os.File, *EngineError) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.file == nil {
		return nil, privacyDenied()
	}
	var info unix.Stat_t
	if unix.Fstat(int(d.file.Fd()), &info) != nil || ValidateOwner(info.Uid, info.Mode&0o777) != nil {
		return nil, privacyDenied()
	}
	fd, e := unix.FcntlInt(d.file.Fd(), unix.F_DUPFD_CLOEXEC, 0)
	if e != nil {
		return nil, privacyDenied()
	}
	return os.NewFile(uintptr(fd), "computer-use-owned"), nil
}
func privateName(name string) bool {
	if len(name) == 0 || len(name) > 80 || name == "." || name == ".." {
		return false
	}
	for _, b := range []byte(name) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '_' && b != '-' && b != '.' {
			return false
		}
	}
	return true
}
func descriptorPath(file *os.File, name string) string {
	return fmt.Sprintf("/proc/self/fd/%d/%s", file.Fd(), name)
}

type ownedFile struct {
	directory   *os.File
	name        string
	device, ino uint64
}

func (o *ownedFile) path() string { return descriptorPath(o.directory, o.name) }
func (o *ownedFile) cleanup() *EngineError {
	if o.directory == nil {
		return nil
	}
	var st unix.Stat_t
	err := unix.Fstatat(int(o.directory.Fd()), o.name, &st, unix.AT_SYMLINK_NOFOLLOW)
	if err == unix.ENOENT {
		return nil
	}
	if err != nil || uint64(st.Dev) != o.device || st.Ino != o.ino || st.Mode&unix.S_IFMT == unix.S_IFLNK {
		return privacyDenied()
	}
	if unix.Unlinkat(int(o.directory.Fd()), o.name, 0) != nil {
		return privacyDenied()
	}
	return nil
}
func ownedAt(dir *os.File, name string) (ownedFile, *EngineError) {
	var st unix.Stat_t
	if unix.Fstatat(int(dir.Fd()), name, &st, unix.AT_SYMLINK_NOFOLLOW) != nil {
		return ownedFile{}, privacyDenied()
	}
	return ownedFile{dir, name, uint64(st.Dev), st.Ino}, nil
}

type PrivateListener struct {
	mu       sync.Mutex
	listener *net.UnixListener
	owned    ownedFile
}

func (d *PrivateDirectory) Listen(name string) (*PrivateListener, *EngineError) {
	if !privateName(name) {
		return nil, privacyDenied()
	}
	dir, e := d.duplicate()
	if e != nil {
		return nil, e
	}
	path := descriptorPath(dir, name)
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		cleanup.Close(dir)
		return nil, privacyDenied()
	}
	listener.SetUnlinkOnClose(false)
	owned, e := ownedAt(dir, name)
	if e != nil {
		cleanup.Close(listener)
		cleanup.Close(dir)
		return nil, e
	}
	result := &PrivateListener{listener: listener, owned: owned}
	if unix.Fchmodat(int(dir.Fd()), name, 0o600, 0) != nil {
		_ = result.Close()
		return nil, privacyDenied()
	}
	return result, nil
}
func peerUID(conn *net.UnixConn) (uint32, *EngineError) {
	raw, e := conn.SyscallConn()
	if e != nil {
		return 0, privacyDenied()
	}
	var cred *unix.Ucred
	var err error
	e = raw.Control(func(fd uintptr) { cred, err = unix.GetsockoptUcred(int(fd), unix.SOL_SOCKET, unix.SO_PEERCRED) })
	if e != nil || err != nil || cred == nil {
		return 0, privacyDenied()
	}
	return cred.Uid, nil
}
func (d *PrivateDirectory) Connect(name string) (*net.UnixConn, *EngineError) {
	if !privateName(name) {
		return nil, privacyDenied()
	}
	dir, e := d.duplicate()
	if e != nil {
		return nil, e
	}
	defer cleanup.Close(dir)
	var st unix.Stat_t
	if unix.Fstatat(int(dir.Fd()), name, &st, unix.AT_SYMLINK_NOFOLLOW) != nil || st.Mode&unix.S_IFMT != unix.S_IFSOCK || st.Uid != uint32(os.Geteuid()) || st.Mode&0o777 != 0o600 {
		return nil, privacyDenied()
	}
	conn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: descriptorPath(dir, name), Net: "unix"})
	if err != nil {
		return nil, privacyDenied()
	}
	uid, e := peerUID(conn)
	if e != nil || ValidatePeerUID(uid, uint32(os.Geteuid())) != nil {
		cleanup.Close(conn)
		return nil, privacyDenied()
	}
	return conn, nil
}
func (l *PrivateListener) Accept() (*net.UnixConn, *EngineError) {
	l.mu.Lock()
	listener := l.listener
	l.mu.Unlock()
	if listener == nil {
		return nil, privacyDenied()
	}
	conn, e := listener.AcceptUnix()
	if e != nil {
		return nil, privacyDenied()
	}
	uid, err := peerUID(conn)
	if err != nil || ValidatePeerUID(uid, uint32(os.Geteuid())) != nil {
		cleanup.Close(conn)
		return nil, privacyDenied()
	}
	return conn, nil
}
func (l *PrivateListener) Cleanup() *EngineError {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.owned.cleanup()
}
func (l *PrivateListener) Close() error {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.listener == nil {
		return nil
	}
	err := l.listener.Close()
	l.listener = nil
	e := l.owned.cleanup()
	_ = l.owned.directory.Close()
	l.owned.directory = nil
	if e != nil {
		return e
	}
	return err
}

type Artifact struct {
	mu      sync.Mutex
	owned   ownedFile
	expires time.Time
}

func (d *PrivateDirectory) Retain(enabled bool, b []byte, expires, now time.Time) (*Artifact, *EngineError) {
	if !enabled {
		return nil, nil
	}
	if !now.Before(expires) || len(b) > MaxFrameBytes {
		return nil, privacyDenied()
	}
	epoch, e := NewEpoch()
	if e != nil {
		return nil, e
	}
	name, e := epoch.Issue(KindFrame)
	if e != nil {
		return nil, e
	}
	dir, e := d.duplicate()
	if e != nil {
		return nil, e
	}
	fd, err := unix.Openat(int(dir.Fd()), name, unix.O_WRONLY|unix.O_CREAT|unix.O_EXCL|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0o600)
	if err != nil {
		cleanup.Close(dir)
		return nil, privacyDenied()
	}
	file := os.NewFile(uintptr(fd), "computer-use-artifact")
	defer cleanup.Close(file)
	owned, e := ownedAt(dir, name)
	if e != nil {
		cleanup.Close(dir)
		return nil, e
	}
	a := &Artifact{owned: owned, expires: expires}
	if writeAll(file, b) != nil || file.Sync() != nil {
		_ = a.Close()
		return nil, privacyDenied()
	}
	return a, nil
}
func (a *Artifact) Path() string {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.owned.directory == nil {
		return ""
	}
	return a.owned.path()
}
func (a *Artifact) Expire(now time.Time) (bool, *EngineError) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if now.Before(a.expires) {
		return false, nil
	}
	if e := a.owned.cleanup(); e != nil {
		return false, e
	}
	return true, nil
}
func (a *Artifact) Cleanup() *EngineError { a.mu.Lock(); defer a.mu.Unlock(); return a.owned.cleanup() }
func (a *Artifact) Close() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.owned.directory == nil {
		return nil
	}
	err := a.owned.cleanup()
	e := a.owned.directory.Close()
	a.owned.directory = nil
	if err != nil {
		return err
	}
	return e
}
