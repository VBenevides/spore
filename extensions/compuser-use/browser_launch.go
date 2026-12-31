package computeruse

import (
	"crypto/sha256"
	"io"
	"os"
)

// BrowserLaunch is a host request to start the reviewed helper. It has no field
// for extra arguments, so a model cannot add sandbox or debugging switches.
type BrowserLaunch struct {
	Executable string
	Digest     [sha256.Size]byte
	Headed     bool
}

const maxHelperBytes = 512 << 20

// CheckBrowserLaunch refuses headed mode, a missing helper, and changed content.
// It does not start a process. The launcher must execute the checked file.
func CheckBrowserLaunch(launch BrowserLaunch) *EngineError {
	if launch.Headed {
		return Rejected(PermissionDenied)
	}
	info, err := os.Lstat(launch.Executable)
	if err != nil || !info.Mode().IsRegular() || info.Mode()&0o111 == 0 || info.Size() > maxHelperBytes {
		e := Rejected(Unsupported)
		e.Message = "The reviewed browser helper is missing or unusable: " + launch.Executable
		return e
	}
	file, err := os.Open(launch.Executable)
	if err != nil {
		return Rejected(Unsupported)
	}
	hash := sha256.New()
	_, copyErr := io.Copy(hash, io.LimitReader(file, maxHelperBytes))
	closeErr := file.Close()
	if copyErr != nil || closeErr != nil || [sha256.Size]byte(hash.Sum(nil)) != launch.Digest {
		return Rejected(PermissionDenied)
	}
	return nil
}
