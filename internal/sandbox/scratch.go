package sandbox

import (
	"context"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	MinScratchMB uint64 = 64
	MaxScratchMB uint64 = 16 << 20

	scratchCheckInterval = 2 * time.Second
	measureBudget        = time.Second
)

// ValidateScratchLimit checks the sandbox_scratch_mb setting. Zero is no limit.
func ValidateScratchLimit(megabytes uint64) error {
	if megabytes == 0 || (megabytes >= MinScratchMB && megabytes <= MaxScratchMB) {
		return nil
	}
	return fmt.Errorf("scratch limit must be 0 or %d..%d mebibytes", MinScratchMB, MaxScratchMB)
}

// allocatedBytes counts the blocks below the roots. It follows no link and
// counts a file with two names once. It reports false when the budget ends.
func allocatedBytes(roots []string, budget time.Duration) (uint64, bool) {
	started := time.Now()
	seen := map[[2]uint64]bool{}
	var total uint64
	pending := append([]string(nil), roots...)
	for visited := 1; len(pending) > 0; visited++ {
		path := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if visited%256 == 0 && time.Since(started) > budget {
			return total, false
		}
		var stat syscall.Stat_t
		if syscall.Lstat(path, &stat) != nil || stat.Mode&syscall.S_IFMT == syscall.S_IFLNK {
			continue
		}
		if stat.Mode&syscall.S_IFMT == syscall.S_IFDIR {
			entries, _ := os.ReadDir(path)
			for _, entry := range entries {
				pending = append(pending, filepath.Join(path, entry.Name()))
			}
		} else if stat.Nlink > 1 {
			id := [2]uint64{uint64(stat.Dev), stat.Ino}
			if seen[id] {
				continue
			}
			seen[id] = true
		}
		total += uint64(stat.Blocks) * 512
	}
	return total, true
}

func humanBytes(bytes uint64) string {
	units := []string{"B", "KiB", "MiB", "GiB", "TiB"}
	value, unit := float64(bytes), 0
	for value >= 1024 && unit < len(units)-1 {
		value /= 1024
		unit++
	}
	return fmt.Sprintf("%.1f %s", value, units[unit])
}

func scratchMessage(used, limit uint64, directory string) string {
	return fmt.Sprintf("session scratch passed its limit: %s used of %s allowed in %s. "+
		"The check runs every %d seconds, so a fast writer can pass the limit "+
		"before the command ends. Free the space or raise `sandbox_scratch_mb`.",
		humanBytes(used), humanBytes(limit), directory, int(scratchCheckInterval.Seconds()))
}

// scratchGuard cancels an operation that passes the scratch limit.
type scratchGuard struct {
	ctx      context.Context
	stop     context.CancelFunc
	done     chan struct{}
	exceeded chan error
}

// startScratchGuard watches the roots. The message names the last root. A zero
// limit gives a guard that does nothing.
func startScratchGuard(ctx context.Context, limit uint64, roots []string, interval time.Duration) *scratchGuard {
	child, stop := context.WithCancel(ctx)
	guard := &scratchGuard{ctx: child, stop: stop, done: make(chan struct{}), exceeded: make(chan error, 1)}
	if limit == 0 || len(roots) == 0 {
		return guard
	}
	go func() {
		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		for {
			select {
			case <-guard.done:
				return
			case <-ticker.C:
			}
			if used, _ := allocatedBytes(roots, measureBudget); used > limit {
				guard.exceeded <- failed(scratchMessage(used, limit, roots[len(roots)-1]))
				stop()
				return
			}
		}
	}()
	return guard
}

// finish ends the watch. It replaces the result of an operation that the guard
// stopped, unless the caller cancelled it.
func (g *scratchGuard) finish(caller context.Context, result Output, err error) (Output, error) {
	close(g.done)
	g.stop()
	if caller.Err() == nil {
		select {
		case exceeded := <-g.exceeded:
			return Output{}, exceeded
		default:
		}
	}
	return result, err
}

// ScratchOwnerMarker names the file that records the owner of a scratch
// directory.
const ScratchOwnerMarker = ".spore-owner"

type scratchOwner struct {
	PID   *uint32 `json:"pid"`
	Start *uint64 `json:"start"`
}

// ClaimScratch records this process as the owner of the directory.
func ClaimScratch(directory string) error {
	pid := uint32(os.Getpid())
	start, _ := GroupStartTicks(os.Getpid())
	text, err := json.Marshal(scratchOwner{&pid, &start}, json.Deterministic(true))
	if err != nil {
		return err
	}
	temporary := filepath.Join(directory, ScratchOwnerMarker+".tmp")
	file, err := os.OpenFile(temporary, os.O_WRONLY|os.O_CREATE|os.O_TRUNC|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return err
	}
	defer cleanup.Close(file)
	if _, err := file.Write(text); err != nil {
		return err
	}
	if err := file.Sync(); err != nil {
		return err
	}
	return os.Rename(temporary, filepath.Join(directory, ScratchOwnerMarker))
}

// OwnerState tells whether the owner of a scratch directory runs.
type OwnerState int

const (
	OwnerUnknown OwnerState = iota
	OwnerLive
	OwnerDead
)

// ScratchOwnerState reads the owner marker.
func ScratchOwnerState(directory string) OwnerState {
	path := filepath.Join(directory, ScratchOwnerMarker)
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() || info.Size() > 256 {
		return OwnerUnknown
	}
	data, err := os.ReadFile(path)
	var owner scratchOwner
	if err != nil || json.Unmarshal(data, &owner) != nil || owner.PID == nil || owner.Start == nil {
		return OwnerUnknown
	}
	if start, ok := GroupStartTicks(int(*owner.PID)); ok && start == *owner.Start {
		return OwnerLive
	}
	return OwnerDead
}
