package harness

// Optional, explicitly requested extension installation, and the check that
// keeps the local ouro-quality skill equal to the installed Ouro. The Ouro
// installation runs the upstream release installer, which is a downloaded shell
// script.

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"time"
	"unicode"

	"golang.org/x/sys/unix"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	extensionSafePath = "/usr/local/go/bin:/usr/bin:/bin"
	// The Ouro release that the upstream installer fetches.
	ouroVersion = "0.2.0"
	// The source fallback commit, used only when the release install fails.
	ouroCommit = "4f5f8cb441de43df0cd11d2a38a4faaffaf95914"
	// The installer of the v0.2.0 commit. It verifies the binary that it fetches.
	ouroInstaller       = "https://raw.githubusercontent.com/VBenevides/Ouro/4f5f8cb441de43df0cd11d2a38a4faaffaf95914/install.sh"
	ouroInstallerSHA256 = "f8df6514e4da8070bf755a6744b9935307eb4ad620aee4a21ec185e3ca283a7c"
	maxExtensionBytes   = 64 << 20
	extensionOutput     = 8192

	ouroSyncVariable = "SPORE_OURO_SKILL_SYNC"
	ouroSyncTimeout  = 10 * time.Second
	ouroSkillLimit   = 256 << 10
)

var typstReleases = map[string]struct{ name, sha256 string }{
	"amd64": {"typst-x86_64-unknown-linux-musl", "a6d077d0a95eed5a2eba715b2dae06be954f624ccbf85758a03f389ded33118c"},
	"arm64": {"typst-aarch64-unknown-linux-musl", "5aa8d74a3d906e60ea12a66ac2f37f8eef1b14cbad7182a745e393a10c23dcee"},
}

// cappedBuffer keeps the first limit bytes and drains the rest, so a verbose
// tool cannot block on a full pipe.
type cappedBuffer struct {
	data  []byte
	limit int
}

func (c *cappedBuffer) Write(p []byte) (int, error) {
	c.data = append(c.data, p[:min(len(p), c.limit-len(c.data))]...)
	return len(p), nil
}

// groupCommand runs a program in its own process group. The whole group stops
// with the context.
func groupCommand(ctx context.Context, program string, arguments ...string) *exec.Cmd {
	command := exec.CommandContext(ctx, program, arguments...)
	command.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	command.Cancel = func() error { return syscall.Kill(-command.Process.Pid, syscall.SIGKILL) }
	command.WaitDelay = 2 * time.Second
	return command
}

// runGroup also stops the helpers that the program left behind.
func runGroup(command *exec.Cmd) error {
	if err := command.Start(); err != nil {
		return err
	}
	defer func() { cleanup.Report(syscall.Kill(-command.Process.Pid, syscall.SIGKILL)) }()
	return command.Wait()
}

type installStep struct {
	ctx             context.Context
	root, workspace string
}

// run runs one build tool with a cleared environment and returns its output.
func (s installStep) run(environment []string, program string, arguments ...string) (string, error) {
	if !extensionExecutable(program, s.workspace) {
		return "", errors.New("required build tool unavailable: " + program)
	}
	ctx, cancel := context.WithTimeout(s.ctx, 300*time.Second)
	defer cancel()
	command := groupCommand(ctx, program, arguments...)
	command.Dir = s.root
	command.Env = append([]string{"PATH=" + extensionSafePath, "HOME=" + s.root}, environment...)
	output, diagnostic := &cappedBuffer{limit: extensionOutput}, &cappedBuffer{limit: extensionOutput}
	command.Stdout, command.Stderr = output, diagnostic
	err := runGroup(command)
	if ctx.Err() != nil {
		return "", errors.New("extension command timed out")
	}
	if _, exited := errors.AsType[*exec.ExitError](err); exited {
		text := strings.Map(func(r rune) rune {
			if unicode.IsControl(r) && r != '\n' {
				return -1
			}
			return r
		}, strings.ToValidUTF8(string(diagnostic.data), "\ufffd"))
		return "", errors.New("extension command failed: " + text)
	}
	return string(output.data), err
}

// fetch downloads a bounded file and checks its SHA-256.
func (s installStep) fetch(url, path, expected string, httpsOnly bool) error {
	sum, err := s.download(url, path, maxExtensionBytes, httpsOnly)
	if err == nil && sum != expected {
		return errors.New("extension checksum mismatch")
	}
	return err
}

// download writes a file of at most limit bytes and returns its SHA-256.
func (s installStep) download(url, path string, limit int64, httpsOnly bool) (string, error) {
	failure := errors.New("extension download failed")
	timeout := 180 * time.Second
	// A larger limit allows more time.
	if limit > maxExtensionBytes {
		timeout = 420 * time.Second
	}
	ctx, cancel := context.WithTimeout(s.ctx, timeout)
	defer cancel()
	client := &http.Client{CheckRedirect: func(request *http.Request, via []*http.Request) error {
		if len(via) >= 10 || httpsOnly && request.URL.Scheme != "https" {
			return failure
		}
		return nil
	}}
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil || httpsOnly && request.URL.Scheme != "https" {
		return "", failure
	}
	meter := &downloadMeter{ctx: s.ctx, progress: InstallProgress{Stage: "Downloading " + strings.TrimSuffix(filepath.Base(path), ".archive")}}
	// The step shows before the server answers.
	ReportInstallProgress(s.ctx, meter.progress)
	response, err := client.Do(request)
	if err != nil {
		return "", failure
	}
	defer cleanup.Close(response.Body)
	if response.StatusCode >= 400 {
		return "", failure
	}
	tooLarge := errors.New("extension download too large")
	if response.ContentLength > limit {
		return "", tooLarge
	}
	file, err := os.Create(path)
	if err != nil {
		return "", err
	}
	defer cleanup.Close(file)
	hash := sha256.New()
	meter.progress.Total = max(response.ContentLength, 0)
	size, err := io.Copy(io.MultiWriter(file, hash, meter), io.LimitReader(response.Body, limit+1))
	if err != nil {
		return "", failure
	}
	if size > limit {
		return "", tooLarge
	}
	return fmt.Sprintf("%x", hash.Sum(nil)), file.Close()
}

func (s installStep) buildTypst() (string, error) {
	release, ok := typstReleases[runtime.GOARCH]
	if !ok {
		return "", errors.New("unsupported Typst architecture")
	}
	archive := filepath.Join(s.root, "typst.tar.xz")
	url := "https://github.com/typst/typst/releases/download/v0.15.1/" + release.name + ".tar.xz"
	if err := s.fetch(url, archive, release.sha256, true); err != nil {
		return "", err
	}
	member := release.name + "/typst"
	ReportInstallProgress(s.ctx, InstallProgress{Stage: "Extracting Typst"})
	_, err := s.run(nil, "/usr/bin/tar", "--extract", "--xz", "--file", archive,
		"--no-same-owner", "--no-same-permissions", "--", member)
	return filepath.Join(s.root, member), err
}

func (s installStep) buildOuro() (string, error) {
	// No system configuration, and no user configuration through the temporary HOME.
	git := func(arguments ...string) (string, error) {
		return s.run([]string{"GIT_CONFIG_NOSYSTEM=1", "GIT_TERMINAL_PROMPT=0"}, "/usr/bin/git", arguments...)
	}
	ReportInstallProgress(s.ctx, InstallProgress{Stage: "Fetching the Ouro source"})
	if _, err := git("init", "."); err != nil {
		return "", err
	}
	if _, err := git("-c", "protocol.file.allow=never", "fetch", "--depth=1", "https://github.com/VBenevides/Ouro", ouroCommit); err != nil {
		return "", err
	}
	head, err := git("rev-parse", "FETCH_HEAD")
	if err != nil {
		return "", err
	}
	if strings.TrimSpace(head) != ouroCommit {
		return "", errors.New("source commit mismatch")
	}
	if _, err := git("checkout", "--detach", ouroCommit); err != nil {
		return "", err
	}
	for _, program := range []string{"/usr/local/go/bin/go", "/usr/bin/go", "/bin/go"} {
		if extensionExecutable(program, s.workspace) {
			output := filepath.Join(s.root, "ouro")
			ReportInstallProgress(s.ctx, InstallProgress{Stage: "Building Ouro from source"})
			_, err := s.run([]string{"CGO_ENABLED=0", "GOTOOLCHAIN=local", "GOENV=off", "GOWORK=off", "GOFLAGS=",
				"GOPROXY=https://proxy.golang.org", "GOSUMDB=sum.golang.org"}, program, "build", "-o", output, "./cmd/ouro")
			return output, err
		}
	}
	return "", errors.New("the Go toolchain is unavailable")
}

// installOuroRelease runs the checked installer into a temporary directory.
func (s installStep) installOuroRelease(url, expected string, httpsOnly bool) (string, error) {
	script := filepath.Join(s.root, "install.sh")
	if err := s.fetch(url, script, expected, httpsOnly); err != nil {
		return "", err
	}
	destination := filepath.Join(s.root, "install")
	ReportInstallProgress(s.ctx, InstallProgress{Stage: "Running the Ouro installer"})
	if _, err := s.run([]string{"OURO_INSTALL_DIR=" + destination, "OURO_VERSION=" + ouroVersion}, "/bin/sh", script); err != nil {
		return "", err
	}
	binary := filepath.Join(destination, "ouro")
	if !extensionExecutable(binary, s.workspace) {
		return "", errors.New("the Ouro installer did not produce an executable")
	}
	return binary, nil
}

// installOuro prefers the release installer. The pinned source build is the
// fallback when no release binary is available.
func installOuro(release, source func() (string, error)) (string, error) {
	binary, releaseErr := release()
	if releaseErr == nil {
		return binary, nil
	}
	binary, sourceErr := source()
	if sourceErr != nil {
		return "", fmt.Errorf("the Ouro release install failed: %v; source build failed: %w", releaseErr, sourceErr)
	}
	return binary, nil
}

// openExtensionDirectory opens or creates a child without following a symlink,
// so a replaced parent cannot redirect a write.
func openExtensionDirectory(parent *os.File, name string) (*os.File, error) {
	if err := unix.Mkdirat(int(parent.Fd()), name, 0o755); err != nil && !errors.Is(err, fs.ErrExist) {
		return nil, err
	}
	descriptor, err := unix.Openat(int(parent.Fd()), name, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	directory := os.NewFile(uintptr(descriptor), name)
	info, err := directory.Stat()
	if err == nil && info.Mode().Perm()&0o022 != 0 {
		err = errors.New("extension directory is writable by other users")
	}
	if err != nil {
		cleanup.Close(directory)
		return nil, err
	}
	return directory, nil
}

func prepareExtensionDirectory(workspace string) (*os.File, error) {
	directory, err := extensionInstallationDir()
	if err != nil {
		return nil, err
	}
	canonical, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		return nil, err
	}
	if relative, err := filepath.Rel(canonical, directory); err != nil || filepath.IsLocal(relative) {
		return nil, errors.New("installation directory is inside workspace")
	}
	home, err := os.OpenFile(filepath.Dir(filepath.Dir(directory)), os.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW, 0)
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(home)
	local, err := openExtensionDirectory(home, ".local")
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(local)
	return openExtensionDirectory(local, "bin")
}

// publishExtension installs the executable into the open directory and never
// replaces a file.
func publishExtension(source string, directory *os.File, name string) error {
	if !extensionKnown(name) {
		return errors.New("unknown extension")
	}
	parent := fmt.Sprintf("/proc/self/fd/%d", directory.Fd())
	destination := parent + "/" + name
	exists := errors.New("extension destination already exists")
	if _, err := os.Lstat(destination); err == nil {
		return exists
	}
	info, err := os.Lstat(source)
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() {
		return errors.New("invalid extension executable")
	}
	input, err := os.Open(source)
	if err != nil {
		return err
	}
	defer cleanup.Close(input)
	temporary, err := os.CreateTemp(parent, ".tmp*")
	if err != nil {
		return err
	}
	defer cleanup.Remove(temporary.Name())
	defer cleanup.Close(temporary)
	if _, err := io.Copy(temporary, input); err != nil {
		return err
	}
	if err := temporary.Chmod(0o755); err != nil {
		return err
	}
	if err := temporary.Sync(); err != nil {
		return err
	}
	if err := os.Link(temporary.Name(), destination); err != nil {
		return errors.New("extension destination could not be installed")
	}
	return nil
}

// InstallExtension installs a known extension into ~/.local/bin when no trusted
// executable of it exists.
func InstallExtension(ctx context.Context, name, workspace string) error {
	if !extensionKnown(name) {
		return errors.New("unknown extension")
	}
	if runtime.GOOS != "linux" {
		return errors.New("extension installation requires Linux")
	}
	if ExtensionInstalled(name, workspace) {
		return nil
	}
	bounded, cancel := context.WithTimeout(ctx, 600*time.Second)
	defer cancel()
	if name == browserExtensionName {
		release, err := browserReleaseForHost()
		if err != nil {
			return err
		}
		root, err := os.MkdirTemp("", "spore-extension-")
		if err != nil {
			return err
		}
		defer cleanup.RemoveAll(root)
		return installStep{bounded, root, workspace}.installBrowser(release, true)
	}
	directory, err := prepareExtensionDirectory(workspace)
	if err != nil {
		return err
	}
	defer cleanup.Close(directory)
	if _, err := os.Lstat(fmt.Sprintf("/proc/self/fd/%d/%s", directory.Fd(), name)); err == nil {
		return errors.New("extension destination already exists")
	}
	root, err := os.MkdirTemp("", "spore-extension-")
	if err != nil {
		return err
	}
	defer cleanup.RemoveAll(root)
	step := installStep{bounded, root, workspace}
	var binary string
	if name == "typst" {
		binary, err = step.buildTypst()
	} else {
		binary, err = installOuro(
			func() (string, error) { return step.installOuroRelease(ouroInstaller, ouroInstallerSHA256, true) },
			step.buildOuro)
	}
	switch {
	case ctx.Err() != nil:
		return ctx.Err()
	case bounded.Err() != nil:
		return errors.New("extension installation timed out")
	case err != nil:
		return err
	}
	return publishExtension(binary, directory, name)
}

// StartOuroSync checks the ouro-quality skill in the background. It starts
// nothing for an offline script, a read-only host, an opt-out or a host without
// Ouro, and then returns nil. The channel closes when the check ends.
func StartOuroSync(ctx context.Context, config *Config) <-chan struct{} {
	switch os.Getenv(ouroSyncVariable) {
	case "0", "off", "false", "no":
		return nil
	}
	if config.Script != nil || config.ReadOnlyHost {
		return nil
	}
	program := extensionLocate("ouro", config.Workspace)
	if program == "" {
		return nil
	}
	stateDir, done := config.StateDir, make(chan struct{})
	go func() {
		defer close(done)
		switch changed, err := syncOuroSkill(ctx, program, stateDir); {
		case err != nil:
			fmt.Fprintf(os.Stderr, "spore: ouro-quality skill check failed: %v\n", err)
		case changed:
			fmt.Fprintln(os.Stderr, "spore: updated the ouro-quality skill from `ouro skill`")
		}
	}()
	return done
}

// syncOuroSkill replaces a different local skill with the output of `ouro
// skill` and keeps the old text in SKILL.md.bak. A missing or symlinked skill
// stays as it is.
func syncOuroSkill(ctx context.Context, program, stateDir string) (bool, error) {
	directory := filepath.Join(stateDir, "skills", "ouro-quality")
	path := filepath.Join(directory, "SKILL.md")
	if info, err := os.Lstat(directory); err != nil || !info.IsDir() {
		return false, nil
	}
	if info, err := os.Lstat(path); err != nil || !info.Mode().IsRegular() {
		return false, nil
	}
	text, err := printedOuroSkill(ctx, program, stateDir)
	if err != nil {
		return false, err
	}
	current, err := os.ReadFile(path)
	if err != nil || string(current) == text {
		return false, err
	}
	for _, file := range []struct {
		name string
		data []byte
	}{{"SKILL.md.bak", current}, {"SKILL.md", []byte(text)}} {
		if err := replaceSkillFile(directory, file.name, file.data); err != nil {
			return false, err
		}
	}
	return true, nil
}

func printedOuroSkill(ctx context.Context, program, directory string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, ouroSyncTimeout)
	defer cancel()
	command := groupCommand(ctx, program, "skill")
	command.Dir, command.Env = directory, []string{}
	output := &cappedBuffer{limit: ouroSkillLimit + 1}
	command.Stdout = output
	err := runGroup(command)
	switch {
	case len(output.data) > ouroSkillLimit:
		return "", errors.New("`ouro skill` output is too large")
	case ctx.Err() != nil:
		return "", errors.New("`ouro skill` timed out")
	}
	// An Ouro release without this command exits with an error.
	named := false
	if rest, ok := strings.CutPrefix(string(output.data), "---\n"); ok {
		header, _, closed := strings.Cut(rest, "\n---")
		for line := range strings.SplitSeq(header, "\n") {
			named = named || closed && strings.TrimSuffix(line, "\r") == "name: ouro-quality"
		}
	}
	if err != nil || !named {
		return "", errors.New("`ouro skill` did not print the skill")
	}
	return strings.ToValidUTF8(string(output.data), "\ufffd"), nil
}

func replaceSkillFile(directory, name string, data []byte) error {
	temporary, err := os.CreateTemp(directory, ".tmp*")
	if err != nil {
		return err
	}
	defer cleanup.Remove(temporary.Name())
	defer cleanup.Close(temporary)
	if _, err := temporary.Write(data); err != nil {
		return err
	}
	if err := temporary.Close(); err != nil {
		return err
	}
	return os.Rename(temporary.Name(), filepath.Join(directory, name))
}
