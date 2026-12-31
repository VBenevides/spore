package tui

import (
	"errors"
	"path/filepath"
	"slices"
)

// LaunchOptions contains client-only flags and the untouched server arguments.
// Help and version take precedence over flag validation, as in the Rust client.
type LaunchOptions struct {
	Server               string
	SSH                  string
	RemoteServer         string
	Plain, Help, Version bool
	Forwarded            []string
}

func ParseLaunch(args []string, executable string, stdinTerminal bool) (LaunchOptions, error) {
	options := LaunchOptions{Server: filepath.Join(filepath.Dir(executable), "spore-server"), Plain: !stdinTerminal}
	if slices.Contains(args, "--version") || slices.Contains(args, "-V") {
		options.Version = true
		return options, nil
	}
	if slices.Contains(args, "--help") || slices.Contains(args, "-h") {
		options.Help = true
		return options, nil
	}
	localExplicit, sshExplicit, remoteExplicit := false, false, false
	for i := 0; i < len(args); i++ {
		value := func(message string) (string, error) {
			i++
			if i >= len(args) {
				return "", errors.New(message)
			}
			return args[i], nil
		}
		var err error
		switch args[i] {
		case "--ssh":
			sshExplicit = true
			options.SSH, err = value("--ssh needs a host")
		case "--remote-server":
			remoteExplicit = true
			options.RemoteServer, err = value("--remote-server needs an absolute path")
		case "--server":
			localExplicit = true
			options.Server, err = value("--server needs a path")
		case "--plain":
			options.Plain = true
		default:
			options.Forwarded = append(options.Forwarded, args[i])
		}
		if err != nil {
			return LaunchOptions{}, err
		}
	}
	if len(options.Forwarded) > 0 && isAuthCommand(options.Forwarded[0]) {
		return LaunchOptions{}, errors.New("run authentication commands with spore-server, outside the conversation")
	}
	if sshExplicit != remoteExplicit || sshExplicit && localExplicit {
		return LaunchOptions{}, errors.New("use --ssh and --remote-server together, without --server")
	}
	// Parsing does not launch an SSH process, but malformed remote execution
	// requests are refused before any process or terminal is acquired.
	if sshExplicit {
		if _, e := SSHArguments(options.SSH, options.RemoteServer, options.Forwarded); e != nil {
			return LaunchOptions{}, e
		}
	}
	options.Forwarded = ApplyAutoResume(options.Forwarded, options.Plain)
	return options, nil
}
func isAuthCommand(value string) bool { return value == "login" || value == "logout" || value == "key" }

// ApplyAutoResume opts interactive clients into workspace resume, without
// overriding explicit launch policy or applying it to plain/auth commands.
func ApplyAutoResume(args []string, plain bool) []string {
	result := slices.Clone(args)
	if plain || len(args) > 0 && isAuthCommand(args[0]) {
		return result
	}
	for _, flag := range []string{"--interactive-resume", "--auto-resume", "--no-auto-resume", "--resume"} {
		if slices.Contains(args, flag) {
			return result
		}
	}
	return append(result, "--interactive-resume")
}
