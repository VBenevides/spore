package policy

import (
	"errors"
	"io/fs"
	"os"
	"syscall"
)

// pathState identifies one version of a file. The zero value is a missing file.
type pathState struct {
	present             bool
	dev, ino            uint64
	mode                uint32
	mtimeSec, mtimeNsec int64
	ctimeSec, ctimeNsec int64
	size                int64
}

func stateOf(info fs.FileInfo) pathState {
	state := pathState{present: true, size: info.Size()}
	if s, ok := info.Sys().(*syscall.Stat_t); ok {
		state.dev, state.ino, state.mode = uint64(s.Dev), uint64(s.Ino), uint32(s.Mode)
		state.mtimeSec, state.mtimeNsec = int64(s.Mtim.Sec), int64(s.Mtim.Nsec)
		state.ctimeSec, state.ctimeNsec = int64(s.Ctim.Sec), int64(s.Ctim.Nsec)
	}
	return state
}

func readPathState(path string) (pathState, error) {
	info, err := os.Lstat(path)
	switch {
	case err == nil:
		return stateOf(info), nil
	case errors.Is(err, fs.ErrNotExist):
		return pathState{}, nil
	default:
		return pathState{}, err
	}
}
