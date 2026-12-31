package harness

import (
	"crypto/rand"
	"errors"
	"io"
	"os"
	"path/filepath"
)

const nameAlphabet = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
const nameLength = 8

func randomSessionName() (string, error) {
	name := make([]byte, 0, nameLength)
	bytes := make([]byte, 32)
	for len(name) < nameLength {
		if _, err := io.ReadFull(rand.Reader, bytes); err != nil {
			return "", rustIOError(err)
		}
		for _, b := range bytes {
			if b >= 248 {
				continue
			}
			name = append(name, nameAlphabet[int(b)%62])
			if len(name) == nameLength {
				break
			}
		}
	}
	return string(name), nil
}

func createNamedSessionWith(directory string, generate func() (string, error)) (string, *Session, error) {
	for range 32 {
		name, err := generate()
		if err != nil {
			return "", nil, err
		}
		session, err := CreateNewSession(filepath.Join(directory, name+".jsonl"))
		if err == nil {
			return name, session, nil
		}
		if errors.Is(err, os.ErrExist) {
			continue
		}
		return "", nil, err
	}
	return "", nil, &rustError{"could not reserve a unique session name after 32 attempts", os.ErrExist}
}

// CreateNamedSession reserves a unique journal in directory.
func CreateNamedSession(directory string) (string, *Session, error) {
	return createNamedSessionWith(directory, randomSessionName)
}
