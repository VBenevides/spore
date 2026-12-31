package sandbox

import (
	"context"
	"errors"
	"io/fs"
	"maps"
	"os"
	"os/exec"
	"slices"
	"strings"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

// shellHome returns the home of the shell. The second result removes a
// temporary home.
func shellHome(profile *Profile) (string, func(), error) {
	if profile.Home == "" {
		home, err := privateDirectory(profile.Scratch, "spore-home-")
		if err != nil {
			return "", nil, err
		}
		return home, func() { cleanup.RemoveAll(home) }, nil
	}
	info, err := os.Lstat(profile.Home)
	switch {
	case err == nil && info.IsDir():
	case err == nil:
		return "", nil, denied("shell home is not a directory: " + profile.Home)
	case errors.Is(err, fs.ErrNotExist):
		if err := os.MkdirAll(profile.Home, 0o700); err != nil {
			return "", nil, err
		}
		if err := os.Chmod(profile.Home, 0o700); err != nil {
			return "", nil, err
		}
	default:
		return "", nil, err
	}
	return profile.Home, func() {}, nil
}

// shell runs a command on the host, without a sandbox. A job reports a
// deadline or a cancel as an exit code.
func shell(ctx, lifetime context.Context, profile *Profile, script string, timeoutMS uint64, job bool, live string) (Output, error) {
	home, remove, err := shellHome(profile)
	if err != nil {
		return Output{}, err
	}
	defer remove()
	if strings.Contains(script, "~") {
		userHome, ok := os.LookupEnv("HOME")
		if !ok {
			return Output{}, denied("user HOME is unavailable")
		}
		if script, err = policy.ExpandTilde(script, userHome); err != nil {
			return Output{}, denied(err.Error())
		}
	}
	program, arguments := "/bin/sh", []string{"-c", script}
	if info, err := os.Stat("/bin/bash"); err == nil && info.Mode().IsRegular() {
		program, arguments = "/bin/bash", append([]string{"-o", "pipefail"}, arguments...)
	}
	command := exec.Command(program, arguments...)
	command.Dir = profile.Workspace
	// A later row replaces an earlier row of the same name.
	command.Env = []string{"PATH=/usr/local/bin:/usr/bin:/bin", "HOME=" + home, "TMPDIR=" + home}
	if profile.InheritEnvironment {
		command.Env = append(command.Env, InheritedEnvironment()...)
		if profile.Home != "" {
			command.Env = append(command.Env, "HOME="+home, "TMPDIR="+home)
		}
	}
	_, noColor := profile.Environment["NO_COLOR"]
	_, forceColor := profile.Environment["FORCE_COLOR"]
	if !noColor && !forceColor {
		command.Env = append(command.Env, "NO_COLOR=1")
	}
	for _, environment := range []map[string]string{profile.Environment, profile.SharedEnvironment} {
		for _, key := range slices.Sorted(maps.Keys(environment)) {
			command.Env = append(command.Env, key+"="+environment[key])
		}
	}
	limit := 50 * 1024
	if job {
		limit = 32_768
	}
	return supervise(ctx, lifetime, command, supervision{
		timeoutMS:    timeoutMS,
		visibleLimit: limit,
		limits:       profile.Limits,
		job:          job,
		headTail:     true,
		shellOutput:  !job,
		live:         live,
		captureRoot:  profile.Scratch,
	})
}
