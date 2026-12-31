package tui

import (
	"errors"
	"os"
	"os/exec"
	"strings"
	"unicode"
	"unicode/utf8"
)

// SSHArguments builds one quoted remote exec command. No local shell is used.
// All forwarding, implicit remote commands and multiplexed sessions are disabled.
func SSHArguments(host, program string, args []string) ([]string, error) {
	ascii := func(s, extra string) bool {
		for _, b := range []byte(s) {
			if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && !strings.ContainsRune(extra, rune(b)) {
				return false
			}
		}
		return true
	}
	if host == "" || len(host) > 255 || strings.HasPrefix(host, "-") || !ascii(host, "._@-") || strings.Count(host, "@") > 1 {
		return nil, errors.New("SSH target must be a bounded host alias or user@host without options")
	}
	total := 0
	for _, a := range args {
		if len(a) > 16384-total || !utf8.ValidString(a) || strings.ContainsFunc(a, unicode.IsControl) {
			return nil, errors.New("remote executable must be an absolute safe path and arguments must be bounded text")
		}
		total += len(a)
	}
	if !strings.HasPrefix(program, "/") || len(program) > 1024 || !ascii(program, "/._-") || len(args) > 128 {
		return nil, errors.New("remote executable must be an absolute safe path and arguments must be bounded text")
	}
	quote := func(s string) string { return "'" + strings.ReplaceAll(s, "'", "'\\''") + "'" }
	remote := "exec " + quote(program)
	for _, a := range args {
		remote += " " + quote(a)
	}
	result := []string{"-T", "-S", "none", "-a", "-x", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "ClearAllForwardings=yes", "-o", "ForwardAgent=no", "-o", "ForwardX11=no", "-o", "PermitLocalCommand=no", "-o", "RemoteCommand=none", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=2", "--", host, remote}
	return result, nil
}

// SSHCommand constructs an unstarted process with a deliberately small local
// environment. It does not read credentials or expose agent state to the server.
func SSHCommand(host, program string, args []string) (*exec.Cmd, error) {
	arguments, e := SSHArguments(host, program, args)
	if e != nil {
		return nil, e
	}
	cmd := exec.Command("/usr/bin/ssh", arguments...)
	cmd.Env = []string{"PATH=/usr/bin:/bin", "LANG=C.UTF-8"}
	for _, key := range []string{"HOME", "SSH_AUTH_SOCK"} {
		if value, ok := os.LookupEnv(key); ok {
			cmd.Env = append(cmd.Env, key+"="+value)
		}
	}
	return cmd, nil
}
