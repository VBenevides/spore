package sandbox

import (
	"bytes"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

const sandboxSSHSocket = "/run/spore-ssh-agent.sock"

// canonical is the absolute path without links. The path must exist.
func canonical(path string) (string, error) {
	if path == "" {
		return "", fs.ErrNotExist
	}
	absolute := path
	if !filepath.IsAbs(path) {
		directory, err := os.Getwd()
		if err != nil {
			return "", err
		}
		// Join would remove ".." before the links resolve.
		absolute = directory + "/" + path
	}
	return filepath.EvalSymlinks(absolute)
}

func ownedAndPrivate(info os.FileInfo) bool {
	stat, ok := info.Sys().(*syscall.Stat_t)
	return ok && int(stat.Uid) == os.Geteuid() && stat.Mode&0o022 == 0
}

func readOwnedFile(source string, before os.FileInfo) ([]byte, bool) {
	if !ownedAndPrivate(before) {
		return nil, false
	}
	resolved, err := canonical(source)
	if err != nil {
		return nil, false
	}
	file, err := os.OpenFile(resolved, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, false
	}
	defer cleanup.Close(file)
	opened, err := file.Stat()
	if err != nil || !opened.Mode().IsRegular() || !os.SameFile(before, opened) || !ownedAndPrivate(opened) {
		return nil, false
	}
	data, err := io.ReadAll(io.LimitReader(file, mib+1))
	return data, err == nil && len(data) <= mib && bytes.IndexByte(data, 0) < 0
}

var publicKeyKinds = []string{
	"ssh-ed25519", "ssh-rsa", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384",
	"ecdsa-sha2-nistp521", "sk-ssh-ed25519@openssh.com",
	"sk-ecdsa-sha2-nistp256@openssh.com", "sk-ssh-ed25519", "sk-ecdsa-sha2-nistp256",
}

// publicHostKey returns one known_hosts entry without its comment.
func publicHostKey(line string) (string, bool) {
	fields := strings.Fields(line)
	marker := ""
	if len(fields) > 0 && (fields[0] == "@cert-authority" || fields[0] == "@revoked") {
		marker, fields = fields[0]+" ", fields[1:]
	}
	if len(fields) < 3 || strings.HasPrefix(fields[0], "@") ||
		!slices.Contains(publicKeyKinds, strings.TrimSuffix(fields[1], "-cert-v01@openssh.com")) {
		return "", false
	}
	for _, b := range []byte(fields[2]) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '+' && b != '/' && b != '=' {
			return "", false
		}
	}
	return marker + fields[0] + " " + fields[1] + " " + fields[2] + "\n", true
}

// knownHosts is the public part of the known_hosts file of the user. The
// second result is false when there is no file or no agent.
func knownHosts(profile *Profile) ([]byte, bool, error) {
	if profile.SSHAgent == "" {
		return nil, false, nil
	}
	invalid := denied("SSH known_hosts: invalid public host-key file")
	home := profile.DenyHome
	if home == "" {
		home = os.Getenv("HOME")
	}
	if !filepath.IsAbs(home) {
		return nil, false, invalid
	}
	home, err := canonical(home)
	if err != nil {
		return nil, false, invalid
	}
	source := filepath.Join(home, ".ssh/known_hosts")
	info, err := os.Lstat(source)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, false, nil
	}
	if err != nil || !info.Mode().IsRegular() || info.Size() > mib {
		return nil, false, invalid
	}
	data, ok := readOwnedFile(source, info)
	if !ok || !utf8.Valid(data) {
		return nil, false, invalid
	}
	public := []byte{}
	for line := range strings.SplitSeq(string(data), "\n") {
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		entry, ok := publicHostKey(line)
		if !ok {
			return nil, false, invalid
		}
		public = append(public, entry...)
	}
	return public, true, nil
}

// sshSocket checks the agent socket that the profile forwards. It returns ""
// when the profile forwards none.
func sshSocket(profile *Profile) (string, error) {
	if profile.SSHAgent == "" {
		return "", nil
	}
	refuse := func(reason string) (string, error) {
		return "", denied("SSH agent forwarding: " + reason)
	}
	if !filepath.IsAbs(profile.SSHAgent) {
		return refuse("socket path must be absolute and non-empty")
	}
	source, err := canonical(profile.SSHAgent)
	if err != nil {
		return refuse("socket is missing or cannot be resolved")
	}
	info, err := os.Stat(source)
	if err != nil {
		return refuse("socket metadata is unavailable")
	}
	if info.Mode()&fs.ModeSocket == 0 {
		return refuse("source must be a Unix socket")
	}
	if stat, ok := info.Sys().(*syscall.Stat_t); !ok || int(stat.Uid) != os.Geteuid() {
		return refuse("socket must be owned by the effective user")
	}
	for _, root := range slices.Concat([]string{profile.Workspace}, profile.ReadOnlyRoots, profile.WritableRoots) {
		resolved, err := canonical(root)
		if err != nil {
			return refuse("shared root cannot be resolved")
		}
		if policy.HasPathPrefix(source, resolved) {
			return refuse("socket must be outside workspace, reference, and writable roots")
		}
	}
	return source, nil
}
