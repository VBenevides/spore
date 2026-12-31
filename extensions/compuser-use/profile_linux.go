//go:build linux

package computeruse

import (
	"os"

	"golang.org/x/sys/unix"

	"github.com/VBenevides/spore/internal/cleanup"
)

// ProfileStore keeps named browser profiles below one private host directory.
// Identifiers never contain paths. It does not read or write browser data.
type ProfileStore struct{ root *PrivateDirectory }

func NewProfileStore(root *PrivateDirectory) (*ProfileStore, *EngineError) {
	if root == nil {
		return nil, Rejected(InvalidRequest)
	}
	return &ProfileStore{root: root}, nil
}

// ProfileLease is the single active owner of one profile.
type ProfileLease struct {
	lock *os.File
	dir  *os.File
}

func (*ProfileLease) UnmarshalJSON([]byte) error { return Rejected(PermissionDenied) }

// Path is valid until Close. Only a trusted browser factory may receive it.
func (l *ProfileLease) Path() string {
	if l.dir == nil {
		return ""
	}
	return descriptorPath(l.dir, ".")
}

func (l *ProfileLease) Close() {
	if l.dir != nil {
		_ = l.dir.Close()
		_ = l.lock.Close()
		l.dir, l.lock = nil, nil
	}
}

// claim takes the profile lock. The lock file stays, so its inode is stable.
func (s *ProfileStore) claim(id string) (root, lock *os.File, failure *EngineError) {
	if !validID(id) || len(id) > 64 {
		return nil, nil, Rejected(InvalidRequest)
	}
	root, failure = s.root.duplicate()
	if failure != nil {
		return nil, nil, failure
	}
	fd, err := unix.Openat(int(root.Fd()), id+".lock", unix.O_RDWR|unix.O_CREAT|unix.O_NOFOLLOW|unix.O_CLOEXEC|unix.O_NONBLOCK, 0o600)
	if err != nil {
		cleanup.Close(root)
		return nil, nil, privacyDenied()
	}
	lock = os.NewFile(uintptr(fd), "computer-use-profile-lock")
	if unix.Flock(fd, unix.LOCK_EX|unix.LOCK_NB) != nil {
		cleanup.Close(lock)
		cleanup.Close(root)
		return nil, nil, Rejected(InputBusy)
	}
	return root, lock, nil
}

func openProfile(root *os.File, id string) (*os.File, *EngineError) {
	fd, err := unix.Openat(int(root.Fd()), id+".profile", unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err == unix.ENOENT {
		return nil, Rejected(TargetChanged)
	}
	if err != nil {
		return nil, privacyDenied()
	}
	var info unix.Stat_t
	if unix.Fstat(fd, &info) != nil || ValidateOwner(info.Uid, info.Mode&0o777) != nil {
		cleanup.Report(unix.Close(fd))
		return nil, privacyDenied()
	}
	return os.NewFile(uintptr(fd), "computer-use-profile"), nil
}

// Create makes an empty private profile. It never imports other browser data.
func (s *ProfileStore) Create(id string) *EngineError {
	root, lock, failure := s.claim(id)
	if failure != nil {
		return failure
	}
	defer cleanup.Close(root)
	defer cleanup.Close(lock)
	if err := unix.Mkdirat(int(root.Fd()), id+".profile", 0o700); err == unix.EEXIST {
		return Rejected(InvalidRequest)
	} else if err != nil {
		return privacyDenied()
	}
	return nil
}

// Open takes ownership of an existing profile. It never creates or repairs one.
func (s *ProfileStore) Open(id string) (*ProfileLease, *EngineError) {
	root, lock, failure := s.claim(id)
	if failure != nil {
		return nil, failure
	}
	defer cleanup.Close(root)
	dir, failure := openProfile(root, id)
	if failure != nil {
		cleanup.Close(lock)
		return nil, failure
	}
	return &ProfileLease{lock: lock, dir: dir}, nil
}

// Delete removes one idle profile. The caller must have a separate explicit
// deletion request. Symlinks inside the profile are removed, not followed.
func (s *ProfileStore) Delete(id string) *EngineError {
	root, lock, failure := s.claim(id)
	if failure != nil {
		return failure
	}
	defer cleanup.Close(root)
	defer cleanup.Close(lock)
	dir, failure := openProfile(root, id)
	if failure != nil {
		return failure
	}
	cleanup.Close(dir)
	confined, err := os.OpenRoot(descriptorPath(root, "."))
	if err != nil {
		return privacyDenied()
	}
	defer cleanup.Close(confined)
	if confined.RemoveAll(id+".profile") != nil {
		return privacyDenied()
	}
	return nil
}
