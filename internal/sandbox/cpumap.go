package sandbox

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"math/rand/v2"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"syscall"

	"golang.org/x/sys/unix"
)

// CPUStateVariable carries the CPU selection across a restart of one process.
const CPUStateVariable = "SPORE_CPU_STATE"

const cpuSetSize = 1024

// CPUMap selects which CPUs a core limit uses.
type CPUMap string

const (
	CPUFirst  CPUMap = "first"
	CPULast   CPUMap = "last"
	CPURandom CPUMap = "random"
	CPUCustom CPUMap = "custom"
)

// UnmarshalJSON accepts only the four CPU map names.
func (m *CPUMap) UnmarshalJSON(data []byte) error {
	var text string
	if json.Unmarshal(data, &text) != nil {
		return errors.New("unknown CPU map")
	}
	switch CPUMap(text) {
	case CPUFirst, CPULast, CPURandom, CPUCustom:
		*m = CPUMap(text)
		return nil
	}
	return errors.New("unknown CPU map")
}

// CPUState is the selection that the current process applied.
type CPUState struct {
	Allowed, Applied []uint16
	Strict           bool
}

func (s CPUState) encode(process int) string {
	strict := 0
	if s.Strict {
		strict = 1
	}
	return fmt.Sprintf("%d;%s;%s;%d", process, FormatCPUList(s.Allowed), FormatCPUList(s.Applied), strict)
}

func decodeCPUState(text string, process int) (CPUState, bool) {
	parts := strings.Split(text, ";")
	if len(parts) < 4 {
		return CPUState{}, false
	}
	owner, err := strconv.ParseUint(parts[0], 10, 32)
	if err != nil || process < 0 || owner != uint64(process) {
		return CPUState{}, false
	}
	allowed, errAllowed := ParseCPUList(parts[1])
	applied, errApplied := ParseCPUList(parts[2])
	return CPUState{allowed, applied, parts[3] == "1"}, errAllowed == nil && errApplied == nil
}

// SessionCPUState is the state that this process received from itself.
func SessionCPUState() (CPUState, bool) {
	return decodeCPUState(os.Getenv(CPUStateVariable), os.Getpid())
}

// ParseCPUList reads a list such as 0-3,8.
func ParseCPUList(text string) ([]uint16, error) {
	invalid := fmt.Errorf("invalid CPU list %q; use a form such as 0-3,8", text)
	number := func(part string) (int, bool) {
		value, err := strconv.ParseUint(strings.TrimPrefix(strings.TrimSpace(part), "+"), 10, 16)
		return int(value), err == nil && value < cpuSetSize
	}
	var cpus []uint16
	for part := range strings.SplitSeq(text, ",") {
		if strings.TrimSpace(part) == "" {
			continue
		}
		first, last, found := strings.Cut(part, "-")
		if !found {
			last = first
		}
		low, okLow := number(first)
		high, okHigh := number(last)
		if !okLow || !okHigh || low > high {
			return nil, invalid
		}
		for cpu := low; cpu <= high; cpu++ {
			cpus = append(cpus, uint16(cpu))
		}
		slices.Sort(cpus)
		cpus = slices.Compact(cpus)
	}
	return cpus, nil
}

// FormatCPUList writes a sorted list with ranges.
func FormatCPUList(cpus []uint16) string {
	var parts []string
	for start := 0; start < len(cpus); {
		end := start
		for end+1 < len(cpus) && int(cpus[end])+1 == int(cpus[end+1]) {
			end++
		}
		if start == end {
			parts = append(parts, strconv.Itoa(int(cpus[start])))
		} else {
			parts = append(parts, fmt.Sprintf("%d-%d", cpus[start], cpus[end]))
		}
		start = end + 1
	}
	return strings.Join(parts, ",")
}

// SelectCPUs returns the CPUs for a session, or nil for no restriction.
func SelectCPUs(mapping CPUMap, count uint16, list string, allowed, previous []uint16) ([]uint16, error) {
	outside := func(cpu uint16) bool { return !slices.Contains(allowed, cpu) }
	if mapping == CPUCustom {
		cpus, err := ParseCPUList(list)
		if err != nil {
			return nil, err
		}
		refused := slices.DeleteFunc(slices.Clone(cpus), func(cpu uint16) bool { return !outside(cpu) })
		if len(refused) > 0 {
			return nil, fmt.Errorf("CPUs %s do not exist or are not allowed; this session may use %s",
				FormatCPUList(refused), FormatCPUList(allowed))
		}
		return cpus, nil
	}
	size := min(int(count), len(allowed))
	if size == 0 {
		return nil, nil
	}
	cpus := slices.Clone(allowed)
	switch mapping {
	case CPULast:
		slices.Reverse(cpus)
	case CPURandom:
		if len(previous) == size && !slices.ContainsFunc(previous, outside) {
			return slices.Clone(previous), nil
		}
		rand.Shuffle(len(cpus), func(i, j int) { cpus[i], cpus[j] = cpus[j], cpus[i] })
	}
	cpus = cpus[:size]
	slices.Sort(cpus)
	return cpus, nil
}

// AllowedCPUs are the CPUs that this session can use.
func AllowedCPUs() ([]uint16, error) {
	if state, ok := SessionCPUState(); ok {
		return state.Allowed, nil
	}
	return currentCPUs()
}

func currentCPUs() ([]uint16, error) {
	var set unix.CPUSet
	if err := unix.SchedGetaffinity(0, &set); err != nil {
		return nil, err
	}
	var cpus []uint16
	for cpu := range cpuSetSize {
		if set.IsSet(cpu) {
			cpus = append(cpus, uint16(cpu))
		}
	}
	return cpus, nil
}

func cpuSet(cpus []uint16) unix.CPUSet {
	var set unix.CPUSet
	for _, cpu := range cpus {
		if int(cpu) < cpuSetSize {
			set.Set(int(cpu))
		}
	}
	return set
}

// pinProcess pins each thread of this process. A thread that the runtime
// starts later inherits the mask of its parent.
func pinProcess(cpus []uint16) error {
	set := cpuSet(cpus)
	for range 2 {
		entries, err := os.ReadDir("/proc/self/task")
		if err != nil {
			return err
		}
		for _, entry := range entries {
			thread, err := strconv.Atoi(entry.Name())
			if err != nil {
				continue
			}
			if err := unix.SchedSetaffinity(thread, &set); err != nil && err != syscall.ESRCH {
				return err
			}
		}
	}
	return nil
}

// startPinned starts the command on a thread that has the mask. The child
// inherits the mask, so each of its threads has it.
func startPinned(command *exec.Cmd, cpus []uint16) error {
	runtime.LockOSThread()
	var before unix.CPUSet
	if err := unix.SchedGetaffinity(0, &before); err != nil {
		runtime.UnlockOSThread()
		return failed("core limit cannot be applied: " + err.Error())
	}
	set := cpuSet(cpus)
	if err := unix.SchedSetaffinity(0, &set); err != nil {
		runtime.UnlockOSThread()
		return failed("core limit cannot be applied: " + err.Error())
	}
	startErr := command.Start()
	// A thread that keeps the wrong mask stays locked. It then ends with
	// its goroutine.
	if unix.SchedSetaffinity(0, &before) == nil {
		runtime.UnlockOSThread()
	}
	return startErr
}

func scopeArguments(cpus []uint16) []string {
	return []string{"--user", "--scope", "--quiet", "--collect", "--property=AllowedCPUs=" + FormatCPUList(cpus), "--"}
}

// launcherLimitsThisCgroup reports a memory or CPU limit on this cgroup. A new
// scope would leave that limit.
func launcherLimitsThisCgroup() bool {
	relative, ok := ownCgroup()
	if !ok {
		return true
	}
	for path := strings.Trim(relative, "/"); path != "" && path != "."; path = filepath.Dir(path) {
		for _, file := range []string{"memory.max", "cpu.max"} {
			value, err := os.ReadFile(filepath.Join(cgroupRoot, path, file))
			if err == nil && !strings.HasPrefix(string(value), "max") {
				return true
			}
		}
	}
	return false
}

func scopeWorks(cpus []uint16) bool {
	if launcherLimitsThisCgroup() {
		return false
	}
	arguments := append(scopeArguments(cpus), "sh", "-c",
		`cat "/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)/cpuset.cpus.effective"`)
	output, err := exec.Command("systemd-run", arguments...).Output()
	if err != nil {
		return false
	}
	got, err := ParseCPUList(string(output))
	return err == nil && slices.Equal(got, cpus)
}

// EnterCPUSession applies the selection to this process. It restarts the
// program when the selection changes. A nil selection removes it.
func EnterCPUSession(selection []uint16, program string, arguments []string) error {
	previous, restarted := SessionCPUState()
	if selection == nil && !restarted {
		return nil
	}
	allowed, err := AllowedCPUs()
	if err != nil {
		return err
	}
	target := selection
	if target == nil {
		target = allowed
	}
	if restarted && slices.Equal(previous.Applied, target) {
		return pinProcess(target)
	}
	strict := (selection != nil || previous.Strict) && scopeWorks(target)
	argv := append([]string{program}, arguments...)
	if strict {
		argv = append(append([]string{"systemd-run"}, scopeArguments(target)...), argv...)
	}
	path, err := exec.LookPath(argv[0])
	if err != nil {
		return err
	}
	environment := append(slices.DeleteFunc(os.Environ(), func(row string) bool {
		return strings.HasPrefix(row, CPUStateVariable+"=")
	}), CPUStateVariable+"="+CPUState{allowed, target, strict}.encode(os.Getpid()))
	return syscall.Exec(path, argv, environment)
}

// CPUSiblings lists the thread groups that share a core with these CPUs.
func CPUSiblings(cpus []uint16) string {
	var groups []string
	for _, cpu := range cpus {
		list, err := os.ReadFile(fmt.Sprintf("/sys/devices/system/cpu/cpu%d/topology/thread_siblings_list", cpu))
		group := strings.TrimSpace(string(list))
		if err == nil && strings.ContainsAny(group, "-,") && !slices.Contains(groups, group) {
			groups = append(groups, group)
		}
	}
	return strings.Join(groups, " ")
}
