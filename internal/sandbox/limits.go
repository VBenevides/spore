package sandbox

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	MinMemoryBytes uint64 = 64 << 20
	MaxMemoryBytes uint64 = 1 << 40
	MaxCores       uint16 = 256
)

var cgroupRoot = "/sys/fs/cgroup"

// Limits restrict the processes of one command. Zero means no limit.
type Limits struct {
	CPUCores    uint16   `json:"cpu_cores"`
	CPUList     []uint16 `json:"cpu_list,omitzero"`
	MemoryBytes uint64   `json:"memory_bytes"`
}

// LimitsFromSettings reads the two settings values.
func LimitsFromSettings(cores uint16, memoryMB uint64) Limits {
	// A value that overflows stays too large and fails validation.
	bytes := memoryMB << 20
	if memoryMB > MaxMemoryBytes>>20 {
		bytes = MaxMemoryBytes + 1
	}
	return Limits{CPUCores: cores, MemoryBytes: bytes}
}

// Validate checks the ranges.
func (l Limits) Validate() error {
	if l.CPUCores > MaxCores {
		return fmt.Errorf("core limit must be 1..%d", MaxCores)
	}
	if l.MemoryBytes != 0 && (l.MemoryBytes < MinMemoryBytes || l.MemoryBytes > MaxMemoryBytes) {
		return fmt.Errorf("memory limit must be %d..%d bytes", MinMemoryBytes, MaxMemoryBytes)
	}
	return nil
}

// cpus returns the mask of the limits, or nil for no restriction.
func (l Limits) cpus() ([]uint16, error) {
	if l.CPUList != nil {
		if len(l.CPUList) == 0 || slices.Max(l.CPUList) >= cpuSetSize {
			return nil, failed("core limit cannot be applied: invalid CPU list")
		}
		return l.CPUList, nil
	}
	if l.CPUCores == 0 {
		return nil, nil
	}
	current, err := currentCPUs()
	if err != nil {
		return nil, failed("core limit cannot be applied: " + err.Error())
	}
	if len(current) == 0 {
		return nil, failed("core limit cannot be applied: the process has no allowed core")
	}
	return current[:min(len(current), int(l.CPUCores))], nil
}

// cgroup is a private cgroup with a memory limit.
type cgroup struct{ path string }

func (c *cgroup) close() {
	if c == nil {
		return
	}
	cleanup.Report(os.WriteFile(filepath.Join(c.path, "cgroup.kill"), []byte("1"), 0))
	cleanup.Report(os.Remove(c.path))
}

// prepare makes the cgroup for a memory limit. It returns nil when the limits
// have no memory limit, and an error when the limit cannot apply.
func (l Limits) prepare() (*cgroup, error) {
	if err := l.Validate(); err != nil {
		return nil, denied(err.Error())
	}
	if l.MemoryBytes == 0 {
		return nil, nil
	}
	group, err := createCgroup(l.MemoryBytes)
	if err != nil {
		return nil, failed("memory limit cannot be enforced here: " + err.Error())
	}
	if group == nil {
		return nil, denied("memory limit cannot be enforced here: no writable cgroup")
	}
	return group, nil
}

func ownCgroup() (string, bool) {
	text, err := os.ReadFile("/proc/self/cgroup")
	if err != nil {
		return "", false
	}
	for line := range strings.SplitSeq(string(text), "\n") {
		if relative, ok := strings.CutPrefix(line, "0::"); ok {
			return relative, true
		}
	}
	return "", false
}

// createCgroup tries this cgroup and then each parent below the root.
func createCgroup(memoryBytes uint64) (*cgroup, error) {
	relative, ok := ownCgroup()
	if !ok {
		return nil, nil
	}
	parent := filepath.Join(cgroupRoot, relative)
	for range 9 {
		if !strings.HasPrefix(parent, cgroupRoot+"/") {
			break
		}
		group, err := tryCgroup(parent, memoryBytes)
		if err != nil || group != nil {
			return group, err
		}
		parent = filepath.Dir(parent)
	}
	return nil, nil
}

var nextCgroup atomic.Uint64

func unavailable(err error) bool {
	return errors.Is(err, fs.ErrPermission) || errors.Is(err, fs.ErrNotExist)
}

func writeControl(path, value string) error {
	// A control file exists already. Never create a plain file.
	file, err := os.OpenFile(path, os.O_WRONLY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return err
	}
	_, err = file.WriteString(value)
	return errors.Join(err, file.Close())
}

func tryCgroup(parent string, memoryBytes uint64) (*cgroup, error) {
	control := filepath.Join(parent, "cgroup.subtree_control")
	current, _ := os.ReadFile(control)
	if !slices.Contains(strings.Fields(string(current)), "memory") {
		// Discarded on purpose: a parent that refuses the controller gives no
		// memory.max file, so the write below fails and the caller moves up.
		_ = writeControl(control, "+memory")
	}
	path := filepath.Join(parent, fmt.Sprintf("spore-%d-%d", os.Getpid(), nextCgroup.Add(1)-1))
	if err := os.Mkdir(path, 0o777); err != nil {
		if unavailable(err) {
			return nil, nil
		}
		return nil, err
	}
	err := writeControl(filepath.Join(path, "memory.max"), strconv.FormatUint(memoryBytes, 10))
	if err == nil {
		// A kernel without swap accounting has no such file.
		err = writeControl(filepath.Join(path, "memory.swap.max"), "0")
		if errors.Is(err, fs.ErrNotExist) {
			err = nil
		}
	}
	if err != nil {
		cleanup.Report(os.Remove(path))
		if unavailable(err) {
			return nil, nil
		}
		return nil, err
	}
	return &cgroup{path}, nil
}
