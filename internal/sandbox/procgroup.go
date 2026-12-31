package sandbox

import (
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

// orphanGrace is the time between SIGTERM and SIGKILL for an orphaned group.
const orphanGrace = 5 * time.Second

// GroupAlive reports whether the process group still has a member.
func GroupAlive(pid int) bool {
	return pid > 1 && syscall.Kill(-pid, 0) == nil
}

// statFields returns the fields after the command name of a stat file. The
// name is in parentheses and can contain spaces.
func statFields(path string) []string {
	text, err := os.ReadFile(path)
	if err != nil {
		return nil
	}
	end := strings.LastIndexByte(string(text), ')')
	if end < 0 {
		return nil
	}
	return strings.Fields(string(text[end+1:]))
}

// GroupStartTicks is the start time of a process in clock ticks since boot. A
// caller compares it to catch a reused pid.
func GroupStartTicks(pid int) (uint64, bool) {
	fields := statFields("/proc/" + strconv.Itoa(pid) + "/stat")
	if len(fields) <= 19 {
		return 0, false
	}
	ticks, err := strconv.ParseUint(fields[19], 10, 64)
	return ticks, err == nil
}

// GroupListeners are the TCP ports that the process group listens on.
func GroupListeners(pid int) []uint16 { return groupListenersIn("/proc", pid) }

func groupListenersIn(root string, group int) []uint16 {
	if group <= 1 {
		return nil
	}
	listening := map[string]uint16{}
	for _, table := range []string{"net/tcp", "net/tcp6"} {
		text, err := os.ReadFile(filepath.Join(root, table))
		if err != nil {
			continue
		}
		for _, line := range strings.Split(string(text), "\n")[1:] {
			fields := strings.Fields(line)
			if len(fields) <= 9 || fields[3] != "0A" {
				continue
			}
			colon := strings.LastIndexByte(fields[1], ':')
			port, err := strconv.ParseUint(fields[1][colon+1:], 16, 16)
			if colon >= 0 && err == nil {
				listening["socket:["+fields[9]+"]"] = uint16(port)
			}
		}
	}
	if len(listening) == 0 {
		return nil
	}
	entries, _ := os.ReadDir(root)
	var ports []uint16
	for _, entry := range entries {
		member := filepath.Join(root, entry.Name())
		if _, err := strconv.ParseUint(entry.Name(), 10, 32); err != nil {
			continue
		}
		fields := statFields(filepath.Join(member, "stat"))
		if len(fields) <= 2 || fields[2] != strconv.Itoa(group) {
			continue
		}
		descriptors, _ := os.ReadDir(filepath.Join(member, "fd"))
		for _, descriptor := range descriptors {
			target, err := os.Readlink(filepath.Join(member, "fd", descriptor.Name()))
			if port, ok := listening[target]; err == nil && ok {
				ports = append(ports, port)
			}
		}
	}
	slices.Sort(ports)
	return slices.Compact(ports)
}

// StopGroup stops a process group that an earlier server recorded. It reports
// false when the group is gone or the identifier is not safe.
func StopGroup(pid int) bool {
	if !GroupAlive(pid) {
		return false
	}
	cleanup.Report(syscall.Kill(-pid, syscall.SIGTERM))
	go func() {
		time.Sleep(orphanGrace)
		// The group keeps the identifier while a member runs.
		cleanup.Report(syscall.Kill(-pid, syscall.SIGKILL))
	}()
	return true
}
