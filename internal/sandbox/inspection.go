package sandbox

import (
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

const (
	maxInspectionTimeoutMS = 120_000
	inspectionLimit        = 32 * 1024
)

var osReleasePath = "/etc/os-release"

func osRelease() Output {
	file, err := os.Open(osReleasePath)
	var data []byte
	if err == nil {
		defer cleanup.Close(file)
		data, err = io.ReadAll(io.LimitReader(file, inspectionLimit+1))
	}
	if err != nil {
		return Output{Stderr: fmt.Sprintf("cannot read %s: %v", osReleasePath, err), ExitCode: 1}
	}
	return Output{
		Stdout:    lossyUTF8(data[:min(len(data), inspectionLimit)]),
		Truncated: len(data) > inspectionLimit,
	}
}

var inspectionPrograms = map[string][]string{
	"pwd":              {"/usr/bin/pwd", "-P"},
	"git_status":       {"status", "--short", "--untracked-files=no", "--ignore-submodules=all"},
	"git_diff_stat":    {"diff", "--stat", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all"},
	"uname":            {"/usr/bin/uname", "-a"},
	"who_am_i":         {"/usr/bin/whoami"},
	"id":               {"/usr/bin/id"},
	"disk_usage":       {"/usr/bin/df", "-h"},
	"memory":           {"/usr/bin/free", "-h"},
	"uptime":           {"/usr/bin/uptime"},
	"processes":        {"/usr/bin/ps", "-eo", "pid,ppid,user,stat,%cpu,%mem,comm", "--sort=-%cpu"},
	"list_dir":         {"/usr/bin/ls", "-la", "--", "."},
	"systemctl_status": {"/usr/bin/systemctl", "status", "--no-pager", "--"},
}

// inspect runs one fixed read-only query. It ignores the profile environment.
func inspect(ctx, lifetime context.Context, profile *Profile, operation Operation) (Output, error) {
	if operation.TimeoutMS < 1 || operation.TimeoutMS > maxInspectionTimeoutMS {
		return Output{}, denied("invalid inspection deadline")
	}
	if ctx.Err() != nil || lifetime.Err() != nil {
		return Output{}, ErrCancelled
	}
	query := operation.Inspection
	kind := query.Kind
	if kind == "os_release" {
		return osRelease(), nil
	}
	arguments, known := inspectionPrograms[kind]
	if !known {
		return Output{}, denied("unknown inspection " + quote(kind))
	}
	directory := profile.Workspace
	switch kind {
	case "list_dir":
		if err := policy.ValidateListDirPath(query.Path); err != nil {
			return Output{}, denied(fmt.Sprintf("list_dir path %s is not allowed: %v", quote(query.Path), err))
		}
		descriptor, err := policy.OpenListDirectory(query.Path)
		if err != nil {
			return Output{}, denied("cannot safely open list_dir directory: " + err.Error())
		}
		// The descriptor pins the admitted directory until the child ends.
		defer func() { cleanup.Report(syscall.Close(descriptor)) }()
		directory = fmt.Sprintf("/proc/self/fd/%d", descriptor)
	case "systemctl_status":
		if err := policy.ValidateSystemctlUnit(query.Unit); err != nil {
			return Output{}, denied(fmt.Sprintf("systemctl_status unit %s is not allowed: %v", quote(query.Unit), err))
		}
		arguments = append(append([]string{}, arguments...), query.Unit)
	case "git_status", "git_diff_stat":
		arguments = append([]string{"/usr/bin/git", "--no-pager", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"}, arguments...)
	}
	home, err := privateDirectory(profile.Scratch, "spore-inspection-")
	if err != nil {
		return Output{}, err
	}
	defer cleanup.RemoveAll(home)
	command := exec.Command(arguments[0], arguments[1:]...)
	command.Dir = directory
	command.Env = []string{
		"PATH=/usr/bin:/bin", "HOME=" + home, "TMPDIR=" + home,
		"GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL=/dev/null", "GIT_OPTIONAL_LOCKS=0",
	}
	return supervise(ctx, lifetime, command, supervision{
		timeoutMS:    min(operation.TimeoutMS, 10_000),
		visibleLimit: inspectionLimit,
	})
}
