package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
	"golang.org/x/sys/unix"
)

const maxTaskBoardBytes = 524288

type savedTaskBoard struct {
	protocol.Closed
	Board    protocol.TaskBoard `json:"board"`
	Previous *[2]jsontext.Value `json:"previous"`
}
type taskStorage struct {
	directory, lock *os.File
	path            string
}

func taskPrivateDirectory(parent *os.File, name string) (*os.File, error) {
	if err := unix.Mkdirat(int(parent.Fd()), name, 0700); err != nil && !errors.Is(err, os.ErrExist) {
		return nil, err
	}
	directory, err := openDirectory(filepath.Join(descriptorPath(parent), name))
	if err != nil {
		return nil, err
	}
	info, err := directory.Stat()
	if err == nil {
		err = privateMetadata(info, "task storage")
	}
	if err == nil {
		err = directory.Sync()
	}
	if err == nil {
		err = parent.Sync()
	}
	if err != nil {
		cleanup.Close(directory)
		return nil, err
	}
	return directory, nil
}
func openTaskStorage(root, session string) (_ *taskStorage, _ savedTaskBoard, err error) {
	board := protocol.TaskBoard{SessionID: session, Phases: []protocol.TaskPhase{}}
	if err := board.Validate(); err != nil {
		return nil, savedTaskBoard{}, err
	}
	if !validSessionID(session) {
		return nil, savedTaskBoard{}, errors.New("invalid task session identity")
	}
	rootDir, err := openDirectory(root)
	if err != nil {
		return nil, savedTaskBoard{}, err
	}
	defer cleanup.Close(rootDir)
	parent, err := taskPrivateDirectory(rootDir, "tasks")
	if err != nil {
		return nil, savedTaskBoard{}, err
	}
	defer cleanup.Close(parent)
	directory, err := taskPrivateDirectory(parent, session)
	if err != nil {
		return nil, savedTaskBoard{}, err
	}
	storage := &taskStorage{directory: directory, path: filepath.Join(root, "tasks", session)}
	success := false
	defer func() {
		if !success {
			cleanup.Report(storage.close())
		}
	}()
	lock, err := os.OpenFile(filepath.Join(descriptorPath(directory), "lock"), os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0600)
	if err != nil {
		return nil, savedTaskBoard{}, err
	}
	storage.lock = lock
	info, err := lock.Stat()
	if err != nil {
		return nil, savedTaskBoard{}, err
	}
	if !info.Mode().IsRegular() {
		return nil, savedTaskBoard{}, errors.New("task lock must be a private regular file")
	}
	if err := privateMetadata(info, "task lock"); err != nil {
		return nil, savedTaskBoard{}, err
	}
	if err := unix.Flock(int(lock.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		return nil, savedTaskBoard{}, fmt.Errorf("task board is already open: %w", err)
	}
	saved := savedTaskBoard{Board: board}
	file, err := os.OpenFile(filepath.Join(descriptorPath(directory), "board.json"), os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return nil, savedTaskBoard{}, err
	}
	if err == nil {
		defer cleanup.Close(file)
		info, err := file.Stat()
		if err != nil {
			return nil, savedTaskBoard{}, err
		}
		if !info.Mode().IsRegular() || info.Size() > maxTaskBoardBytes {
			return nil, savedTaskBoard{}, errors.New("task board must be a private bounded file")
		}
		if err := privateMetadata(info, "task board"); err != nil {
			return nil, savedTaskBoard{}, err
		}
		bytes, err := io.ReadAll(io.LimitReader(file, maxTaskBoardBytes+1))
		if err != nil {
			return nil, savedTaskBoard{}, err
		}
		if len(bytes) > maxTaskBoardBytes {
			return nil, savedTaskBoard{}, errors.New("task board exceeds size limit")
		}
		if err := protocol.Decode(bytes, &saved); err != nil {
			return nil, savedTaskBoard{}, errors.New("invalid task board; contents were not logged")
		}
		if err := saved.Board.Validate(); err != nil {
			return nil, savedTaskBoard{}, err
		}
		if saved.Board.SessionID != session || !validTaskReceipt(saved) {
			return nil, savedTaskBoard{}, errors.New("task board identity or receipt is invalid")
		}
	}
	success = true
	return storage, saved, nil
}
func validTaskReceipt(saved savedTaskBoard) bool {
	if saved.Previous == nil {
		return true
	}
	revision, ok := valueUint(saved.Previous[0])
	if !ok || revision == ^uint64(0) || revision+1 != saved.Board.Revision {
		return false
	}
	signature, ok := valueString(saved.Previous[1])
	return ok && len(signature) == 64 && strings.Trim(signature, "0123456789abcdefABCDEF") == ""
}
func (s *taskStorage) save(saved savedTaskBoard) error {
	bytes, err := json.Marshal(saved, json.Deterministic(true))
	if err != nil {
		return err
	}
	if len(bytes) > maxTaskBoardBytes {
		return errors.New("task board exceeds size limit")
	}
	current, err := os.Lstat(s.path)
	if err != nil {
		return err
	}
	opened, err := s.directory.Stat()
	if err != nil {
		return err
	}
	if !current.IsDir() || !os.SameFile(current, opened) {
		return errors.New("task directory was replaced; reopen the session")
	}
	parent := descriptorPath(s.directory)
	file, err := os.CreateTemp(parent, ".board-")
	if err != nil {
		return err
	}
	temporary := file.Name()
	defer cleanup.Remove(temporary)
	defer cleanup.Close(file)
	if _, err := file.Write(bytes); err != nil {
		return err
	}
	if err := file.Sync(); err != nil {
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	if err := os.Rename(temporary, filepath.Join(parent, "board.json")); err != nil {
		return err
	}
	return s.directory.Sync()
}
func (s *taskStorage) close() error {
	var first, second error
	if s.lock != nil {
		first = s.lock.Close()
		s.lock = nil
	}
	if s.directory != nil {
		second = s.directory.Close()
		s.directory = nil
	}
	return errors.Join(first, second)
}
