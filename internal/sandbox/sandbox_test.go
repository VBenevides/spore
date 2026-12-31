package sandbox

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func run(t *testing.T, profile *Profile, script string, job bool) (Output, error) {
	t.Helper()
	if profile.Workspace == "" {
		profile.Workspace = t.TempDir()
	}
	ctx := context.Background()
	return shell(ctx, ctx, profile, script, 10_000, job, "")
}

func waitGone(t *testing.T, group int) {
	t.Helper()
	for deadline := time.Now().Add(5 * time.Second); GroupAlive(group); {
		if time.Now().After(deadline) {
			testutil.Check(t, syscall.Kill(-group, syscall.SIGKILL))
			t.Fatalf("group %d is still alive", group)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestShellEnvironment(t *testing.T) {
	profile := &Profile{}
	for _, step := range []struct {
		environment  map[string]string
		script, want string
	}{
		{nil, `printf %s "${NO_COLOR-unset}"`, "1"},
		{map[string]string{"NO_COLOR": "explicit"}, `printf %s "$NO_COLOR"`, "explicit"},
		{map[string]string{"FORCE_COLOR": "1"}, `printf %s:%s "${NO_COLOR-unset}" "$FORCE_COLOR"`, "unset:1"},
	} {
		profile.Environment = step.environment
		output, err := run(t, profile, step.script, false)
		if err != nil || output.Stdout != step.want {
			t.Errorf("%s: %q, %v", step.script, output.Stdout, err)
		}
	}
	profile.Environment = map[string]string{"LANG": "old"}
	profile.SharedEnvironment = map[string]string{"LANG": "shared", "TOKEN": "t", "EMPTY": ""}
	for _, job := range []bool{false, true} {
		output, err := run(t, profile, `printf %s:%s:%s "$TOKEN" "$LANG" "${EMPTY-unset}"`, job)
		if err != nil || output.Stdout != "t:shared:" {
			t.Errorf("job %v: %q, %v", job, output.Stdout, err)
		}
	}
	t.Setenv("OPENAI_API_KEY", "secret")
	t.Setenv("SPORE_X", "secret")
	for _, row := range InheritedEnvironment() {
		if strings.Contains(row, "secret") {
			t.Error("inherited", row)
		}
	}
}

func TestExitAndOutputBounds(t *testing.T) {
	output, err := run(t, &Profile{}, "false | true", false)
	if err != nil || output.ExitCode != 1 {
		t.Errorf("pipefail: %+v, %v", output, err)
	}
	output, err = run(t, &Profile{}, "kill -TERM $$", false)
	if err != nil || output.ExitCode != 128+15 {
		t.Errorf("signal: %+v, %v", output, err)
	}
	ctx := context.Background()
	output, err = supervise(ctx, ctx, exec.Command("/bin/sh", "-c", "seq 1 1000; echo TAIL-MARKER"),
		supervision{timeoutMS: 5000, visibleLimit: 512})
	if err != nil || !output.Truncated || strings.Contains(output.Stdout, "TAIL-MARKER") {
		t.Fatalf("head only: %+v, %v", output, err)
	}
	logs, _, _ := strings.Cut(strings.SplitN(output.Stderr, "Full output: ", 2)[1], " (private")
	defer func() { testutil.Check(t, os.RemoveAll(logs)) }()
	full, err := os.ReadFile(logs + "/stdout")
	if err != nil || !strings.Contains(string(full), "TAIL-MARKER") {
		t.Error("full log", err)
	}
	_, err = supervise(ctx, ctx, exec.Command("/bin/sh", "-c", "head -c 9000000 /dev/zero"),
		supervision{timeoutMS: 5000, visibleLimit: 512})
	if !errors.Is(err, ErrFailed) || !strings.Contains(err.Error(), "8 MiB") {
		t.Error("ceiling", err)
	}
	_, err = shell(ctx, ctx, &Profile{Workspace: t.TempDir()}, "true", MaxShellTimeoutMS+1, false, "")
	if !errors.Is(err, ErrDenied) {
		t.Error("timeout range", err)
	}
}

func TestOutputCleanup(t *testing.T) {
	data := append([]byte("\x1b[31mred\x1b[0m\rprogress 1\x1b[K\rprogress 2\x1b[K\n"), strings.Repeat("A", 100_000)...)
	data = append(data, "\x1b["+strings.Repeat("0", 100_000)...)
	cleaned := cleanOutput(data)
	if !strings.HasPrefix(cleaned, "progress 2\n") || strings.ContainsAny(cleaned, "\r\x1b") {
		t.Error("cleanup", cleaned[:40])
	}
	for _, step := range []struct {
		limit         int
		first, second string
		want          string
		truncated     bool
	}{
		{8, "abc\r", "\ndef", "abc\ndef", false},
		{64, "small output\n", "that fits\n", "small output\nthat fits\n", false},
		{8, "a\nbc", "defghij", "a\n\n[output truncated: first 2 bytes / last 4 bytes]\nghij", true},
		{8, "abcd", "efghijkl", "\n[output truncated: first 0 bytes / last 4 bytes]\nijkl", true},
	} {
		capture := newHeadTail(step.limit)
		capture.push([]byte(step.first), 0)
		capture.push([]byte(step.second), len(step.first))
		got, truncated := capture.finish(len(step.first) + len(step.second))
		if got != step.want || truncated != step.truncated {
			t.Errorf("%q %q: %q %v", step.first, step.second, got, truncated)
		}
	}
	// The same answers as Rust String::from_utf8_lossy.
	for input, want := range map[string]string{
		"a\xffb": "a\ufffdb", "\xe2\x82": "\ufffd", "\xe2\x82a": "\ufffda",
		"\xe0\x80\x80": "\ufffd\ufffd\ufffd", "\xf0\x90\x80\xc0": "\ufffd\ufffd",
		"\xed\xa0\x80": "\ufffd\ufffd\ufffd",
	} {
		if got := lossyUTF8([]byte(input)); got != want {
			t.Errorf("%q: %q", input, got)
		}
	}
}

// E1: a limit that cannot apply stops the command.
func TestLimitFailureStopsTheCommand(t *testing.T) {
	marker := t.TempDir() + "/ran"
	saved := cgroupRoot
	cgroupRoot = t.TempDir()
	defer func() { cgroupRoot = saved }()
	for name, limits := range map[string]Limits{
		"memory without cgroup": {MemoryBytes: MinMemoryBytes},
		"memory out of range":   {MemoryBytes: 1},
		"cores out of range":    {CPUCores: MaxCores + 1},
		"empty CPU list":        {CPUList: []uint16{}},
		"absent CPU":            {CPUList: []uint16{cpuSetSize - 1}},
		"CPU above the set":     {CPUList: []uint16{cpuSetSize}},
	} {
		if _, err := run(t, &Profile{Limits: limits}, "touch "+marker, false); err == nil {
			t.Error(name, "did not stop the command")
		}
		if _, err := os.Stat(marker); err == nil {
			t.Fatal(name, "ran the command")
		}
	}
	if LimitsFromSettings(0, 1<<50).Validate() == nil {
		t.Error("an overflow is accepted")
	}
}

func TestMemoryLimitApplies(t *testing.T) {
	output, err := run(t, &Profile{Limits: Limits{MemoryBytes: MinMemoryBytes}},
		`cat "/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)/memory.max"`, false)
	if errors.Is(err, ErrDenied) || errors.Is(err, ErrFailed) {
		t.Skip("no writable cgroup:", err)
	}
	if err != nil || output.Stdout != strconv.FormatUint(MinMemoryBytes, 10)+"\n" {
		t.Errorf("%+v, %v", output, err)
	}
}

// E2: the child gets the standard streams only.
func TestChildDescriptors(t *testing.T) {
	extra, err := os.Open("/dev/null")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, extra)
	output, err := run(t, &Profile{}, `ls -l /proc/$$/fd; true`, false)
	if err != nil {
		t.Fatal(err)
	}
	seen := 0
	for line := range strings.Lines(output.Stdout) {
		fields := strings.Fields(line)
		if len(fields) < 4 || fields[len(fields)-2] != "->" {
			continue
		}
		number, target := fields[len(fields)-3], fields[len(fields)-1]
		seen++
		// Bash keeps a high descriptor for its own use.
		if fd, _ := strconv.Atoi(number); fd > 2 && fd < 10 || number == "0" && target != "/dev/null" {
			t.Error("descriptor", line)
		}
	}
	if seen < 3 {
		t.Error("no descriptor list", output.Stdout)
	}
}

// E3: cancel, deadline, and a normal end kill the whole group.
func TestGroupDiesWithTheCommand(t *testing.T) {
	for _, name := range []string{"cancel", "deadline", "exit"} {
		script := "sleep 100 & sleep 100 & wait"
		if name == "exit" {
			script = "sleep 100 >/dev/null 2>&1 & true"
		}
		live := t.TempDir() + "/job"
		ctx, cancel := context.WithCancel(context.Background())
		if name == "cancel" {
			time.AfterFunc(300*time.Millisecond, cancel)
		}
		timeout := uint64(10_000)
		if name == "deadline" {
			timeout = 300
		}
		output, err := shell(ctx, context.Background(), &Profile{Workspace: t.TempDir()}, script, timeout, true, live)
		cancel()
		want := map[string]int{"cancel": 130, "deadline": 124, "exit": 0}[name]
		if err != nil || output.ExitCode != want {
			t.Fatal(name, output, err)
		}
		text, err := os.ReadFile(live + ".pid")
		group, _ := strconv.Atoi(string(text))
		if err != nil || group <= 1 {
			t.Fatal("no pid record", err)
		}
		waitGone(t, group)
	}
}

// E3: the exit of Spore kills the group, also after SIGKILL.
func TestGroupDiesWithTheParent(t *testing.T) {
	if live := os.Getenv("SANDBOX_TEST_LIVE"); live != "" {
		ctx := context.Background()
		_, err := shell(ctx, ctx, &Profile{Workspace: t.TempDir()}, "sleep 100", 0, true, live)
		testutil.Check(t, err)
		return
	}
	live := t.TempDir() + "/job"
	parent := exec.Command(os.Args[0], "-test.run=^TestGroupDiesWithTheParent$")
	parent.Env = append(os.Environ(), "SANDBOX_TEST_LIVE="+live, "TMPDIR="+t.TempDir())
	if err := parent.Start(); err != nil {
		t.Fatal(err)
	}
	defer testutil.Call(t, parent.Process.Kill)
	group := 0
	for deadline := time.Now().Add(10 * time.Second); group <= 1 && time.Now().Before(deadline); {
		text, _ := os.ReadFile(live + ".pid")
		group, _ = strconv.Atoi(string(text))
		time.Sleep(10 * time.Millisecond)
	}
	if !GroupAlive(group) {
		t.Fatal("the command did not start")
	}
	// The pid record comes after the watchdog registration.
	testutil.Check(t, parent.Process.Kill())
	// Discarded on purpose: Wait reports the kill.
	_ = parent.Wait()
	waitGone(t, group)
}

// E4: each thread of the child has the mask, and Spore keeps its own.
func TestAffinity(t *testing.T) {
	before, err := currentCPUs()
	if err != nil {
		t.Fatal(err)
	}
	if len(before) < 2 {
		t.Skip("one CPU")
	}
	output, err := run(t, &Profile{Limits: Limits{CPUList: before[1:2]}},
		`sleep 0.1 | grep -h Cpus_allowed_list /proc/self/task/*/status`, false)
	want := "Cpus_allowed_list:\t" + strconv.Itoa(int(before[1])) + "\n"
	if err != nil || output.Stdout != want {
		t.Errorf("%q, %v", output.Stdout, err)
	}
	after, _ := currentCPUs()
	if !slices.Equal(before, after) {
		t.Error("the parent mask changed", after)
	}
}

func TestCPUSelection(t *testing.T) {
	allowed := []uint16{0, 1, 2, 3, 8, 9}
	pick := func(mapping CPUMap, count uint16, list string, previous ...uint16) string {
		cpus, err := SelectCPUs(mapping, count, list, allowed, previous)
		if err != nil {
			return err.Error()
		}
		return FormatCPUList(cpus)
	}
	for got, want := range map[string]string{
		pick(CPUFirst, 2, ""):           "0-1",
		pick(CPULast, 2, ""):            "8-9",
		pick(CPULast, 99, ""):           "0-3,8-9",
		pick(CPUFirst, 0, "0"):          "",
		pick(CPURandom, 3, "", 1, 3, 9): "1,3,9",
		pick(CPUCustom, 1, " 8-9, 1 "):  "1,8-9",
		pick(CPUCustom, 0, "3-5"):       "CPUs 4-5 do not exist or are not allowed; this session may use 0-3,8-9",
	} {
		if got != want {
			t.Errorf("got %q, want %q", got, want)
		}
	}
	for _, text := range []string{"a", "3-1", "1-", "-1", "999999", "1024"} {
		if _, err := ParseCPUList(text); err == nil {
			t.Error("accepted", text)
		}
	}
	state := CPUState{[]uint16{0, 1, 2}, []uint16{1}, true}
	got, ok := decodeCPUState(state.encode(42), 42)
	if !ok || got.encode(42) != state.encode(42) {
		t.Error("state", got)
	}
	if _, ok := decodeCPUState(state.encode(42), 43); ok {
		t.Error("another process trusts the state")
	}
}

func TestListeners(t *testing.T) {
	if _, ok := GroupStartTicks(os.Getpid()); !ok {
		t.Error("no start ticks")
	}
	root := t.TempDir()
	testutil.Check(t, os.MkdirAll(root+"/net", 0o700))
	testutil.Check(t, os.MkdirAll(root+"/7/fd", 0o700))
	testutil.Check(t, os.WriteFile(root+"/net/tcp", []byte("header\n 0: 00000000:1F90 00000000:0000 0A 0 0 0 0 0 99\n"), 0o600))
	testutil.Check(t, os.WriteFile(root+"/7/stat", []byte("7 (a ) b) S 1 5 5 0"), 0o600))
	testutil.Check(t, os.Symlink("socket:[99]", root+"/7/fd/3"))
	if got := groupListenersIn(root, 5); !slices.Equal(got, []uint16{8080}) {
		t.Error(got)
	}
}
