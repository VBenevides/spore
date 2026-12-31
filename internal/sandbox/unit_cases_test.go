//go:build unix

package sandbox

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/policy"
)

func TestSystemInspectionOutputs(t *testing.T) {
	for _, path := range []string{"/proc/self/root", "/proc/self/cwd", "/proc/thread-self/root"} {
		_, err := inspect(context.Background(), context.Background(), &Profile{},
			Operation{Kind: OpInspect, Inspection: policy.Inspection{Kind: "list_dir", Path: path}, TimeoutMS: 1000})
		if !errors.Is(err, ErrDenied) {
			t.Error(path, err)
		}
	}
	output, err := inspect(context.Background(), context.Background(), &Profile{Workspace: t.TempDir()},
		Operation{Kind: OpInspect, Inspection: policy.Inspection{Kind: "list_dir", Path: "/etc"}, TimeoutMS: 1000})
	if err != nil || output.ExitCode != 0 || output.Stdout == "" {
		t.Error(output, err)
	}

	saved := osReleasePath
	defer func() { osReleasePath = saved }()
	osReleasePath = t.TempDir() + "/os-release"
	put(t, osReleasePath, "NAME=Spore\nVERSION=1\n")
	if output := osRelease(); output.ExitCode != 0 || output.Stdout != "NAME=Spore\nVERSION=1\n" || output.Stderr != "" || output.Truncated {
		t.Error(output)
	}
	put(t, osReleasePath, strings.Repeat("a", inspectionLimit+4096))
	if output := osRelease(); output.ExitCode != 0 || len(output.Stdout) != inspectionLimit || !output.Truncated {
		t.Error(output.ExitCode, len(output.Stdout), output.Truncated)
	}
	osReleasePath += ".missing"
	if output := osRelease(); output.ExitCode != 1 || output.Stdout != "" || !strings.Contains(output.Stderr, "cannot read") {
		t.Error(output)
	}
}

func TestLimitSettings(t *testing.T) {
	none := LimitsFromSettings(0, 0)
	if group, err := none.prepare(); err != nil || group != nil || none.CPUCores != 0 || none.MemoryBytes != 0 {
		t.Error(none, err)
	}
	set := LimitsFromSettings(2, 512)
	if set.CPUCores != 2 || set.MemoryBytes != 512*mib || set.Validate() != nil {
		t.Error(set)
	}
	for _, limits := range []Limits{{MemoryBytes: MinMemoryBytes - 1}, {CPUCores: MaxCores + 1}} {
		if limits.Validate() == nil {
			t.Error("accepted", limits)
		}
	}
	if relative, ok := ownCgroup(); ok && !strings.HasPrefix(relative, "/") {
		t.Error(relative)
	}
}

func TestQuotaRanges(t *testing.T) {
	all := QuotaCapabilities{AggregateProcesses: true, Memory: true, CPU: true, Tmp: true}
	zero, many, slow := uint32(0), uint32(17), uint32(10)
	for _, request := range []QuotaRequest{{MaxProcesses: &zero}, {MaxProcesses: &many}, {CPUMillis: &slow}} {
		if _, err := NewQuotaReport(request, "docker", all); err == nil {
			t.Error("accepted", request)
		}
	}
	memory, processes := uint64(64*mib), uint32(4)
	for _, row := range []struct {
		request QuotaRequest
		total   uint64
	}{{QuotaRequest{MaxProcesses: &processes, MemoryBytes: &memory}, 256 * mib}, {QuotaRequest{MemoryBytes: &memory}, 0}} {
		report, err := NewQuotaReport(row.request, "docker", all)
		total := report.AggregateMemoryBytes
		if err != nil || (total == nil) != (row.total == 0) || total != nil && *total != row.total {
			t.Error(row, report, err)
		}
	}
}

func TestLongestLoopTimeAndStateText(t *testing.T) {
	saved := timingEnabled
	defer func() { timingEnabled = saved }()
	timingEnabled = func() bool { return true }
	var timer LoopTimer
	timer.Wake()
	time.Sleep(50 * time.Millisecond)
	timer.Finish()
	timer.Wake()
	timer.Finish()
	if time.Duration(loopLongest.Load()) < 50*time.Millisecond {
		t.Error(loopLongest.Load())
	}
	if cpus, err := ParseCPUList(" 8, 0-2,1 "); err != nil || !slices.Equal(cpus, []uint16{0, 1, 2, 8}) || FormatCPUList(cpus) != "0-2,8" {
		t.Error(cpus, err)
	}
	if cpus, err := ParseCPUList(""); err != nil || len(cpus) != 0 {
		t.Error(cpus, err)
	}
	if _, ok := decodeCPUState("garbage", 42); ok {
		t.Error("accepted garbage")
	}
}
