package sandbox

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"sync"
	"syscall"
	"time"

	"golang.org/x/sys/unix"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/policy"
)

const (
	sandboxDocuments   = "/run/spore-documents"
	sandboxRequest     = "/run/spore-request.json"
	workerResponseText = 65536
)

// sandboxSearchPath finds bwrap and unshare. The host PATH is not used.
var sandboxSearchPath = []string{"/usr/bin", "/bin"}

func systemProgram(name string) (string, error) {
	for _, directory := range sandboxSearchPath {
		if path := join(directory, name); isExecutable(path) {
			return path, nil
		}
	}
	return "", failed("command did not start: the program " + name + " was not found")
}

// BubblewrapBackend runs operations in a Bubblewrap sandbox or a container.
type BubblewrapBackend struct {
	worker    string
	scanLimit int
	container *containerRuntime
}

// NewBubblewrapBackend uses the given worker program.
func NewBubblewrapBackend(worker string) *BubblewrapBackend {
	return &BubblewrapBackend{worker: worker, scanLimit: MaxScanLimit}
}

// SetScanLimit changes the largest number of entries of the secret scan.
func (b *BubblewrapBackend) SetScanLimit(limit int) error {
	if limit < 1 || limit > MaxScanLimit {
		return denied("sandbox scan limit must be between 1 and 1000000")
	}
	b.scanLimit = limit
	return nil
}

// SetContainer makes the backend use Docker or Podman with a local image.
func (b *BubblewrapBackend) SetContainer(engine, image string) error {
	runtime, err := newContainerRuntime(engine, image)
	b.container = runtime
	return err
}

func (b *BubblewrapBackend) Name() string {
	if b.container != nil {
		return b.container.engine
	}
	return "bubblewrap"
}

type systemPath struct{ host, link string }

type bubblewrapEnvironment struct {
	profile     Profile
	worker      string
	container   *containerRuntime
	noexec      string
	output      string
	documents   string
	sessionTmp  string
	life        *lifetime
	integration chan struct{}
	ledger      quotaLedger
	quota       QuotaReport
	system      []systemPath
	resolver    []mountPair
	home        string // the read-only home, or ""
	homeName    string
	toolchains  toolchains
	scanLimit   int
	// protected are the git and Spore settings of the writable roots at startup.
	protected []deniedMask
	remove    sync.Once
}

// Create prepares a sandbox and runs one command in it. A sandbox that cannot
// start is an error.
func (b *BubblewrapBackend) Create(ctx context.Context, profile Profile) (Environment, error) {
	environment, err := b.prepare(profile)
	if err != nil {
		return nil, err
	}
	if _, err := environment.Execute(ctx, Operation{Kind: OpShell, Command: "true", TimeoutMS: 2000}); err != nil {
		cleanup.Call(environment.Shutdown)
		return nil, err
	}
	return environment, nil
}

// hostHome is the home of the user for the rules and aliases.
func hostHome(profile *Profile) (string, bool) {
	if profile.DenyHome != "" {
		return profile.DenyHome, true
	}
	return os.LookupEnv("HOME")
}

var reservedHomeParents = []string{
	"/tmp", "/output", "/workspace", "/references", "/usr", "/etc", "/proc",
	"/dev", "/run", "/bin", "/sbin", "/lib", "/lib64",
}

func validateHomePath(home string) error {
	switch {
	case !filepath.IsAbs(home):
		return denied("read-only home must be an absolute path; HOME is " + home)
	case filepath.Clean(home) == "/":
		return denied("read-only home must be a non-root directory")
	}
	for _, reserved := range reservedHomeParents {
		if within(home, reserved) {
			return denied(fmt.Sprintf("read-only home %s lies below %s, which the sandbox builds itself; set HOME to another directory or turn off Make home visible", home, reserved))
		}
	}
	return nil
}

// homeAliases mounts each writable root below the home also at its path below
// the sandbox home.
func homeAliases(profile *Profile, readOnlyHome bool) []mountPair {
	home, found := hostHome(profile)
	if !found {
		return nil
	}
	target := "/output/home"
	if readOnlyHome {
		target = home
	}
	var aliases []mountPair
	for _, root := range profile.WritableRoots {
		if relative, ok := stripPrefix(root, home); ok {
			if alias := join(target, relative); alias != root {
				aliases = append(aliases, mountPair{root, alias})
			}
		}
	}
	return aliases
}

var homeSecrets = []string{
	".spore/auth", ".spore/auth.json", ".local/share/spore/auth",
	".local/share/spore/auth.json", ".ssh", ".aws", ".azure", ".config/gh",
	".cargo/credentials", ".cargo/credentials.toml", ".npmrc", ".netrc",
	".git-credentials", ".pypirc", ".kube/config",
}

func presentMasks(root string, names []string, targets ...string) []deniedMask {
	var masks []deniedMask
	for _, name := range names {
		info, err := os.Lstat(join(root, name))
		if err != nil {
			continue
		}
		for _, target := range targets {
			masks = append(masks, deniedMask{join(target, name), info.IsDir()})
		}
	}
	return masks
}

func systemPaths() ([]systemPath, error) {
	var paths []systemPath
	for _, host := range []string{"/bin", "/sbin", "/lib", "/lib64"} {
		if _, err := os.Stat(host); err != nil {
			continue
		}
		link, err := os.Readlink(host)
		if err != nil {
			info, statErr := os.Lstat(host)
			if statErr != nil || info.Mode()&fs.ModeSymlink != 0 {
				return nil, err
			}
			link = ""
		}
		paths = append(paths, systemPath{host, link})
	}
	return paths, nil
}

// resolvedAs follows the links of path. The result must be a directory or a
// regular file, as directory selects.
func resolvedAs(path string, directory bool) (string, bool) {
	source, err := canonical(path)
	if err != nil {
		return "", false
	}
	info, err := os.Stat(source)
	ok := err == nil && (directory && info.IsDir() || !directory && info.Mode().IsRegular())
	return source, ok
}

func resolverPaths() []mountPair {
	var paths []mountPair
	add := func(target string, directory bool) {
		if source, ok := resolvedAs(target, directory); ok {
			paths = append(paths, mountPair{source, target})
		}
	}
	for _, path := range []string{"/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf"} {
		add(path, false)
	}
	for _, path := range []string{"/etc/ssl", "/etc/ca-certificates", "/usr/share/ca-certificates"} {
		add(path, true)
	}
	return paths
}

func folderIsNoexec(folder string) bool {
	var stat unix.Statfs_t
	return unix.Statfs(folder, &stat) == nil && stat.Flags&unix.ST_NOEXEC != 0
}

var noexecMountSupported = sync.OnceValue(func() bool {
	unshare, err := systemProgram("unshare")
	if err != nil {
		return false
	}
	directory, err := privateDirectory("", "spore-noexec-probe-")
	if err != nil {
		return false
	}
	defer cleanup.RemoveAll(directory)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, unshare, "-Urm", "--propagation", "private", "sh", "-c",
		`mount --bind "$1" "$1" && mount -o remount,bind,noexec "$1"`, "sh", directory)
	command.Env = []string{"PATH=/usr/bin:/bin"}
	return command.Run() == nil
})

// downloadNoexec returns the download folder when the sandbox must mount it
// without execute rights. A host that cannot do this denies the sandbox.
func downloadNoexec(folder string, supported, already bool) (string, error) {
	if folder == "" || !isDirectory(folder) || already {
		return "", nil
	}
	if !supported {
		return "", denied(fmt.Sprintf("the download folder %s needs a noexec mount and this host does not allow one; move the state directory to a noexec mount or allow user namespaces", folder))
	}
	return folder, nil
}

// RemoveOutputTree removes a tree even when directories inside it are read
// only. Links are removed, never followed.
func RemoveOutputTree(root string) { removeOutputTree(root) }

func removeOutputTree(root string) {
	var openUp func(path string, depth int)
	openUp = func(path string, depth int) {
		info, err := os.Lstat(path)
		if err != nil || !info.IsDir() || depth > 64 {
			return
		}
		if info.Mode().Perm()&0o700 != 0o700 {
			cleanup.Report(os.Chmod(path, 0o700))
		}
		entries, _ := os.ReadDir(path)
		for _, entry := range entries {
			openUp(join(path, entry.Name()), depth+1)
		}
	}
	openUp(root, 0)
	cleanup.RemoveAll(root)
}

// privateSessionTmp makes the /tmp of a session. The scratch directory name is
// the session identifier.
func privateSessionTmp(profile *Profile) (string, error) {
	if profile.Scratch == "" {
		return "", nil
	}
	id := filepath.Base(profile.Scratch)
	if !ValidSessionID(id) {
		return "", nil
	}
	state := join(filepath.Dir(filepath.Clean(profile.Scratch)), "tmp")
	path, notice, err := placePrivateTmp(HostTmp(), state, id, filesystemOf)
	if err != nil {
		return "", err
	}
	if err := ensurePrivateTmp(path); err != nil {
		return "", err
	}
	if notice != "" {
		fmt.Fprintln(os.Stderr, "spore: "+notice)
	}
	return path, nil
}

func (b *BubblewrapBackend) prepare(profile Profile) (*bubblewrapEnvironment, error) {
	socket, err := validateAndResolve(&profile)
	if err != nil {
		return nil, err
	}
	profile.SSHAgent = socket
	if b.container != nil && socket != "" {
		return nil, denied("SSH agent forwarding is unsupported by Docker/Podman: daemon-local socket mounts cannot be guaranteed")
	}
	if !isDirectory(profile.Workspace) || profile.Workspace == "/" {
		return nil, denied("workspace must be a non-root directory")
	}
	worker, err := canonical(b.worker)
	if err != nil {
		return nil, err
	}
	e := &bubblewrapEnvironment{
		profile: profile, worker: worker, container: b.container,
		life: newLifetime(), integration: make(chan struct{}, 1),
	}
	for _, root := range profile.ReadOnlyRoots {
		if !isDirectory(root) {
			return nil, denied("read-only root must be a directory")
		}
	}
	download := profile.DownloadDir
	already := download != "" && folderIsNoexec(download)
	supported := already || download == "" || noexecMountSupported()
	if e.noexec, err = downloadNoexec(download, supported, already); err != nil {
		return nil, err
	}
	if profile.ReadOnlyHome {
		if b.container != nil {
			return nil, denied("read-only home is available only with the bubblewrap backend")
		}
		name, found := hostHome(&profile)
		if !found {
			return nil, denied("HOME is not set")
		}
		if err := validateHomePath(name); err != nil {
			return nil, err
		}
		home, err := canonical(name)
		if err != nil {
			return nil, err
		}
		if err := validateHomePath(home); err != nil {
			return nil, err
		}
		if !isDirectory(home) {
			return nil, denied("read-only home must be a non-root directory")
		}
		e.home, e.homeName = home, name
	}
	if b.container == nil {
		if e.toolchains, err = discoverToolchains(profile.Workspace, profile.ReadOnlyRoots, os.Getenv); err != nil {
			return nil, err
		}
	}
	// Startup reports what a command could not hide.
	e.scanLimit = b.scanLimit
	for _, root := range profile.WritableRoots {
		targets := []string{root}
		for _, alias := range homeAliases(&profile, e.home != "") {
			if alias.source == root {
				targets = append(targets, alias.target)
			}
		}
		e.protected = append(e.protected, presentMasks(root, []string{".git/hooks", ".git/config", ".spore"}, targets...)...)
	}
	if _, _, err = e.secretMasks(false); err != nil {
		return nil, err
	}
	if err := ValidateScratchLimit(profile.ScratchLimitMB); err != nil {
		return nil, denied(err.Error())
	}
	contained := b.container != nil
	e.quota, err = NewQuotaReport(profile.Quota, b.Name(), QuotaCapabilities{true, contained, contained, contained})
	if err != nil {
		return nil, denied(err.Error())
	}
	if e.system, err = systemPaths(); err != nil {
		return nil, err
	}
	e.resolver = resolverPaths()

	if e.output, err = privateDirectory(profile.Scratch, "spore-sandbox-output-"); err != nil {
		return nil, err
	}
	cleanup.Report(ClaimScratch(e.output))
	fail := func(err error) (*bubblewrapEnvironment, error) {
		cleanup.Call(e.Shutdown)
		return nil, err
	}
	if b.container == nil {
		if err := e.toolchains.prepare(e.output); err != nil {
			return fail(err)
		}
		if e.sessionTmp, err = privateSessionTmp(&e.profile); err != nil {
			return fail(err)
		}
	}
	if e.documents, err = privateDirectory("", "spore-documents-"); err != nil {
		return fail(err)
	}
	return e, nil
}

// secretMasks finds the paths to hide in the workspace, the other mounted roots
// and the toolchains. Each command calls it again, so a secret that appears
// later is hidden from the next command. A later call hides a directory that it
// cannot list.
func (e *bubblewrapEnvironment) secretMasks(later bool) (maskSet, []deniedMask, error) {
	var masks maskSet
	profile := &e.profile
	rules := profile.denyRules()
	matcher, err := profile.denyMatcher()
	if err != nil {
		return masks, nil, err
	}
	var open func(string) bool
	if matcher != nil {
		open = matcher.Opens
	}
	scan := scanner{names: denyNamePatterns(rules), limit: e.scanLimit, later: later, open: open}
	if err := scan.scan(profile.Workspace, "/workspace"); err != nil {
		return masks, nil, err
	}
	for index, root := range profile.ReadOnlyRoots {
		if err := scan.scan(root, fmt.Sprintf("/references/%d", index)); err != nil {
			return masks, nil, err
		}
	}
	masks.hidden = scan.masks
	if profile.Network && isDirectory("/etc/ssl/private") {
		masks.hidden = append(masks.hidden, deniedMask{"/etc/ssl/private", true})
	}
	if e.home != "" {
		masks.hidden = append(masks.hidden, presentMasks(e.home, homeSecrets, e.home)...)
	}
	aliases := homeAliases(profile, e.home != "")

	named := 0
	for _, mask := range masks.hidden {
		if scan.names.match(filepath.Base(mask.path)) {
			named++
		}
	}
	if named > maxDenyMasks {
		return masks, nil, maskLimitError()
	}
	if matcher != nil {
		if err := e.applyDenyRules(&masks, rules, aliases); err != nil {
			return masks, nil, err
		}
	}
	// A repository that a command makes keeps its settings, so git works in it.
	views := bindViews(e.mountArguments("", maskSet{}))
	for _, mask := range e.protected {
		if host, ok := views.host(mask.path); ok {
			if _, err := os.Lstat(host); err != nil {
				continue // a mask would create it on the host
			}
		}
		masks.hidden = append(masks.hidden, mask)
	}
	tools := scanner{limit: e.scanLimit, count: scan.count, later: later, open: open}
	for _, mount := range e.toolchains.mounts {
		if isDirectory(mount.source) {
			if err := tools.scan(mount.source, mount.target); err != nil {
				return masks, nil, err
			}
		}
	}
	return masks, tools.masks, nil
}

// validateAndResolve checks the profile and returns the agent socket.
func validateAndResolve(profile *Profile) (string, error) {
	if err := ValidateShellEnvironment(profile.Environment); err != nil {
		return "", err
	}
	if err := ValidateSharedEnvironment(profile.SharedEnvironment); err != nil {
		return "", err
	}
	socket, err := sshSocket(profile)
	if err != nil {
		return "", err
	}
	return socket, prepareProfile(profile)
}

func (e *bubblewrapEnvironment) applyDenyRules(masks *maskSet, rules policy.DenyPaths, aliases []mountPair) error {
	home := e.profile.DenyHome
	if home == "" {
		home = e.home
	}
	if resolved, err := canonical(home); err == nil {
		home = resolved
	} else if home == "" {
		home = "/"
	}
	mounts := []mountPair{{e.profile.Workspace, "/workspace"}}
	for index, root := range e.profile.ReadOnlyRoots {
		mounts = append(mounts, mountPair{root, fmt.Sprintf("/references/%d", index)})
	}
	if e.home != "" {
		mounts = append(mounts, mountPair{e.home, e.home})
	}
	for _, root := range e.profile.WritableRoots {
		mounts = append(mounts, mountPair{root, root})
	}
	for _, mount := range append(mounts, aliases...) {
		if err := masks.apply(rules, home, mount.source, mount.target); err != nil {
			return err
		}
	}
	return nil
}

func (e *bubblewrapEnvironment) sandboxHome() string {
	if e.home != "" {
		return e.home
	}
	return "/output/home"
}

// mountArguments are the arguments of the file system of the sandbox.
func (e *bubblewrapEnvironment) mountArguments(empty string, masks maskSet) []string {
	profile := &e.profile
	out := []string{
		"--unshare-all", "--unshare-user", "--disable-userns", "--die-with-parent",
		"--new-session", "--cap-drop", "ALL", "--clearenv", "--ro-bind", "/usr", "/usr",
	}
	if profile.Network {
		out = append(out, "--share-net", "--dir", "/etc")
		for _, path := range e.resolver {
			out = append(out, "--ro-bind", path.source, path.target)
		}
	}
	for _, path := range e.system {
		if path.link != "" {
			out = append(out, "--symlink", path.link, path.host)
		} else {
			out = append(out, "--ro-bind", path.host, path.host)
		}
	}
	out = append(out, "--proc", "/proc", "--dev", "/dev")
	if e.sessionTmp != "" {
		out = append(out, "--bind", e.sessionTmp, "/tmp")
	} else {
		out = append(out, "--tmpfs", "/tmp")
	}
	out = append(out, "--dir", "/home", "--dir", "/run", "--bind", profile.Workspace, "/workspace")
	if e.home != "" {
		out = append(out, "--ro-bind", e.home, e.home)
		if name := e.homeName; name != e.home && filepath.IsAbs(name) && !slices.Contains(components(name), "..") {
			if real, err := canonical(name); err == nil && real == e.home {
				out = append(out, "--symlink", e.home, name)
			}
		}
	}
	for _, root := range profile.ReadOnlyRoots {
		out = append(out, "--ro-bind", root, root)
	}
	if !slices.ContainsFunc([]string{"/workspace", "/output", "/references"}, func(reserved string) bool {
		return within(profile.Workspace, reserved)
	}) {
		out = append(out, "--bind", profile.Workspace, profile.Workspace)
	}
	out = append(out, "--bind", e.output, "/output")
	for index, root := range profile.ReadOnlyRoots {
		out = append(out, "--ro-bind", root, fmt.Sprintf("/references/%d", index))
	}
	if folder := profile.DownloadDir; folder != "" && isDirectory(folder) {
		target, ok := sandboxTarget(folder, profile.Workspace, "/workspace")
		if !ok {
			target = folder
		}
		out = append(out, "--bind", folder, target)
	}
	for _, root := range profile.WritableRoots {
		out = append(out, "--bind", root, root)
	}
	for _, alias := range homeAliases(profile, e.home != "") {
		out = append(out, "--bind", alias.source, alias.target)
	}
	// A bind can show a mounted file at a second path, and each path needs the
	// mask. A read-only bind comes first, so it uncovers no hidden file.
	views := bindViews(out)
	for _, mask := range masks.readOnly {
		for _, target := range views.paths(mask.target) {
			out = append(out, "--ro-bind", mask.source, target)
		}
	}
	for _, mask := range masks.hidden {
		for _, found := range views.unlinked(mask) {
			for _, target := range views.paths(found.path) {
				out = append(out, "--ro-bind", maskSource(found, empty), target)
			}
		}
	}
	return out
}

// mountViews are the binds of a sandbox in mount order.
type mountViews []mountPair

func bindViews(arguments []string) mountViews {
	var views mountViews
	for i := 0; i+2 < len(arguments); i++ {
		if arguments[i] == "--bind" || arguments[i] == "--ro-bind" {
			views = append(views, mountPair{arguments[i+1], arguments[i+2]})
			i += 2
		}
	}
	return views
}

// host returns the host file that a sandbox path shows. The last bind over a
// path decides it.
func (views mountViews) host(path string) (string, bool) {
	for _, view := range slices.Backward(views) {
		if relative, ok := stripPrefix(path, view.target); ok {
			return join(view.source, relative), true
		}
	}
	return "", false
}

// shown returns the sandbox paths of a host file.
func (views mountViews) shown(host string) []string {
	var out []string
	for _, view := range views {
		if below, ok := stripPrefix(host, view.source); ok {
			if path := join(view.target, below); !slices.Contains(out, path) {
				out = append(out, path)
			}
		}
	}
	return out
}

// paths returns path and every other sandbox path of the same host file.
func (views mountViews) paths(path string) []string {
	out := []string{path}
	if host, ok := views.host(path); ok {
		for _, other := range views.shown(host) {
			if other != path {
				out = append(out, other)
			}
		}
	}
	return out
}

// resolve follows the links of a host file as the sandbox does, where a link
// can name a path that only the sandbox has, as /workspace.
func (views mountViews) resolve(host string) (string, bool) {
	for range 40 {
		link, err := os.Readlink(host)
		if err != nil {
			break
		}
		if !filepath.IsAbs(link) {
			link = filepath.Join(filepath.Dir(host), link)
		} else if inside, ok := views.host(link); ok {
			link = inside
		}
		host = link
	}
	real, err := filepath.EvalSymlinks(host)
	return real, err == nil
}

// unlinked returns the masks that hide one path. A symbolic link cannot be
// mounted over, so its target is hidden instead.
func (views mountViews) unlinked(mask deniedMask) []deniedMask {
	host, ok := views.host(mask.path)
	if !ok {
		return []deniedMask{mask}
	}
	info, err := os.Lstat(host)
	if errors.Is(err, fs.ErrNotExist) {
		return nil // it went after the scan, and a mask would create it
	}
	if err != nil || info.Mode()&fs.ModeSymlink == 0 {
		return []deniedMask{mask}
	}
	real, ok := views.resolve(host)
	if !ok {
		return nil // the link leads nowhere
	}
	// A system file holds no user secret, and a hidden certificate bundle
	// would break TLS. A mask over a whole mounted root would leave no sandbox
	// to use.
	workspace, _ := views.host("/workspace")
	system := (within(real, "/usr") || within(real, "/etc/ssl/certs")) && !within(real, workspace)
	if system || slices.ContainsFunc(views, func(view mountPair) bool { return within(view.source, real) }) {
		return nil
	}
	info, err = os.Stat(real)
	if err != nil {
		return nil
	}
	var out []deniedMask
	for _, path := range views.shown(real) {
		out = append(out, deniedMask{path, info.IsDir()})
	}
	return out
}

func maskSource(mask deniedMask, empty string) string {
	if mask.directory {
		return empty
	}
	return "/dev/null"
}

// sshArguments forwards the agent socket and the public host keys. The keys
// pass as an open descriptor, which the command gets as descriptor 3.
func (e *bubblewrapEnvironment) sshArguments() ([]string, *os.File, error) {
	// The socket is checked again for each command.
	source, err := sshSocket(&e.profile)
	if source == "" || err != nil {
		return nil, nil, err
	}
	out := []string{"--ro-bind", source, sandboxSSHSocket, "--setenv", "SSH_AUTH_SOCK", sandboxSSHSocket}
	hosts, found, err := knownHosts(&e.profile)
	if !found || err != nil {
		return out, nil, err
	}
	snapshot, err := os.CreateTemp("", "spore-known-hosts-")
	if err != nil {
		return nil, nil, err
	}
	if err := os.Remove(snapshot.Name()); err != nil {
		return nil, nil, errors.Join(err, snapshot.Close())
	}
	if _, err = snapshot.Write(hosts); err == nil {
		_, err = snapshot.Seek(0, io.SeekStart)
	}
	if err != nil {
		return nil, nil, errors.Join(err, snapshot.Close())
	}
	return append(out, "--dir", "/etc/ssh", "--ro-bind-data", "3", "/etc/ssh/ssh_known_hosts"), snapshot, nil
}

// command builds the sandbox command that runs inner. Call close after it
// ends.
func (e *bubblewrapEnvironment) command(empty string, inner ...string) (*exec.Cmd, func(), error) {
	ssh, hosts, err := e.sshArguments()
	if err != nil {
		return nil, nil, err
	}
	done := func() {
		if hosts != nil {
			cleanup.Close(hosts)
		}
	}
	masks, toolMasks, err := e.secretMasks(true)
	if err != nil {
		done()
		return nil, nil, err
	}
	arguments := e.mountArguments(empty, masks)
	arguments = append(arguments, ssh...)
	arguments = append(arguments, e.toolchains.arguments()...)
	for _, mask := range toolMasks {
		arguments = append(arguments, "--ro-bind", maskSource(mask, empty), mask.path)
	}
	temporary := "/output"
	if e.sessionTmp != "" {
		temporary = "/tmp"
	}
	arguments = append(arguments, "--setenv", "HOME", e.sandboxHome(), "--setenv", "TMPDIR", temporary)
	arguments = append(arguments, inner...)
	bwrap, err := systemProgram("bwrap")
	if err != nil {
		done()
		return nil, nil, err
	}
	program := bwrap
	if e.noexec != "" {
		if program, err = systemProgram("unshare"); err != nil {
			done()
			return nil, nil, err
		}
		arguments = append([]string{"-Urm", "--propagation", "private", "sh", "-c",
			`folder=$1; shift; mount --bind "$folder" "$folder" || exit 99; mount -o remount,bind,noexec "$folder" || exit 99; exec "$@"`,
			"sh", e.noexec, bwrap}, arguments...)
	}
	command := exec.Command(program, arguments...)
	command.Env = []string{"PATH=/usr/bin:/bin"}
	if hosts != nil {
		command.ExtraFiles = []*os.File{hosts}
	}
	return command, done, nil
}

// translate maps a host path to its path in the sandbox.
func (e *bubblewrapEnvironment) translate(path string) (string, error) {
	if !filepath.IsAbs(path) {
		return path, nil
	}
	if relative, ok := stripPrefix(path, e.profile.Workspace); ok {
		return join("/workspace", relative), nil
	}
	if e.home != "" {
		if within(path, e.home) {
			return path, nil
		}
		if relative, ok := stripPrefix(path, e.homeName); ok {
			return join(e.home, relative), nil
		}
	}
	for index, root := range e.profile.ReadOnlyRoots {
		if relative, ok := stripPrefix(path, root); ok {
			return join(fmt.Sprintf("/references/%d", index), relative), nil
		}
	}
	if within(path, "/workspace") || within(path, "/references") || within(path, "/output") {
		return path, nil
	}
	return "", denied("absolute path is outside sandbox roots")
}

// translateOperation changes the paths of a copy of the operation.
func (e *bubblewrapEnvironment) translateOperation(operation Operation) (Operation, error) {
	var err error
	switch operation.Kind {
	case OpVerifiedEditFiles:
		operation.Files = slices.Clone(operation.Files)
		for i, file := range operation.Files {
			if file.Kind != OpVerifiedEdit && file.Kind != OpVerifiedEditBatch {
				return operation, denied("files accepts only verified edits")
			}
			if operation.Files[i], err = e.translateOperation(file); err != nil {
				return operation, err
			}
		}
	case OpVerifiedEdit, OpVerifiedEditBatch:
		// The check reads the host, where a sandbox name does not exist.
		if err = ioFailure(validateEditPath(&e.profile, e.hostEditPath(operation.Path))); err == nil {
			operation.Path, err = e.translate(operation.Path)
		}
	case OpReadBatch:
		operation.Requests = slices.Clone(operation.Requests)
		for i := range operation.Requests {
			if operation.Requests[i].Path, err = e.translate(operation.Requests[i].Path); err != nil {
				return operation, err
			}
		}
	case OpRead, OpReadRaw, OpReadRawSlice, OpFingerprint, OpWrite, OpEdit, OpSearch, OpASTSearch, OpLSP:
		operation.Path, err = e.translate(operation.Path)
	}
	return operation, err
}

// workerProfile is the profile of the worker inside the sandbox. The sandbox
// mounts apply the path rules, so the worker has none.
func (e *bubblewrapEnvironment) workerProfile(cacheReads bool) Profile {
	environment := map[string]string{}
	maps.Copy(environment, e.toolchains.environment)
	maps.Copy(environment, e.profile.Environment)
	if e.sessionTmp != "" {
		environment["TMPDIR"] = "/tmp"
	}
	writable := slices.Clone(e.profile.WritableRoots)
	for _, alias := range homeAliases(&e.profile, e.home != "") {
		writable = append(writable, alias.target)
	}
	shared := maps.Clone(e.profile.SharedEnvironment)
	delete(shared, "SSH_AUTH_SOCK")
	if e.profile.SSHAgent != "" {
		if shared == nil {
			shared = map[string]string{}
		}
		shared["SSH_AUTH_SOCK"] = sandboxSSHSocket
	}
	roots := slices.Clone(e.profile.ReadOnlyRoots)
	for index := range e.profile.ReadOnlyRoots {
		roots = append(roots, fmt.Sprintf("/references/%d", index))
	}
	roots = append(roots, "/output")
	if e.home != "" {
		roots = append(roots, e.home)
	}
	profile := Profile{
		AllowUnsandboxed:  true,
		Workspace:         "/workspace",
		ReadOnlyRoots:     roots,
		WritableRoots:     writable,
		Environment:       environment,
		SharedEnvironment: shared,
		Home:              e.sandboxHome(),
		Scratch:           "/output",
		DenyPaths:         &policy.DenyPaths{},
		DownloadDir:       e.profile.DownloadDir,
		NoDocumentCache:   !cacheReads,
	}
	if cacheReads {
		profile.DocumentCache = sandboxDocuments
	}
	return profile
}

func addTimeout(timeout, extra, ceiling uint64) uint64 {
	if timeout >= ceiling-extra {
		return ceiling
	}
	return timeout + extra
}

// operationTimeout is the deadline of the whole sandbox. Zero is none.
func operationTimeout(operation Operation) uint64 {
	t := operation.TimeoutMS
	switch operation.Kind {
	case OpInspect:
		return min(t, 10_000) + 2000
	case OpRead, OpReadBatch, OpWrite, OpVerifiedEdit, OpVerifiedEditBatch, OpVerifiedEditFiles, OpSearch:
		return 0
	case OpShell:
		if t == 0 {
			return 0
		}
		return addTimeout(t, 2000, MaxShellTimeoutMS+2000)
	case OpManagedShell:
		return addTimeout(t, 4000, 86_400_000)
	case OpDebug:
		return addTimeout(t, 4000, MaxCommandTimeoutMS+4000)
	}
	return 5000
}

type workerRequest struct {
	Profile   Profile   `json:"profile"`
	Operation Operation `json:"operation"`
}

type workerResponse struct {
	Output *Output `json:"output"`
	Error  string  `json:"error,omitzero"`
}

func workerOutput(output Output) (Output, error) {
	if output.ExitCode != 0 {
		return Output{}, failed("sandbox worker failed: " + output.Stderr)
	}
	var response workerResponse
	if json.Unmarshal([]byte(output.Stdout), &response) != nil {
		return Output{}, failed("sandbox worker returned invalid or oversized output")
	}
	if response.Output == nil {
		if response.Error == "" {
			response.Error = "worker returned no result"
		}
		return Output{}, failed(response.Error)
	}
	return *response.Output, nil
}

func (e *bubblewrapEnvironment) Isolation() Isolation {
	backend := "bubblewrap"
	if e.container != nil {
		backend = e.container.engine
	}
	return Isolation{Backend: backend, Filesystem: true, Network: true}
}

func (e *bubblewrapEnvironment) Workspace() string                  { return "/workspace" }
func (e *bubblewrapEnvironment) CaptureDirectory() (string, string) { return e.output, "/output" }
func (e *bubblewrapEnvironment) Quota() QuotaReport                 { return e.quota }

func (e *bubblewrapEnvironment) Shutdown() error {
	e.life.close()
	e.remove.Do(func() {
		removeOutputTree(e.output)
		if e.documents != "" {
			cleanup.RemoveAll(e.documents)
		}
	})
	return nil
}

func (e *bubblewrapEnvironment) Execute(ctx context.Context, operation Operation) (output Output, err error) {
	done, err := e.life.enter()
	if err != nil {
		return Output{}, err
	}
	defer done()
	release, err := e.ledger.acquire(e.quota.AggregateProcesses)
	if err != nil {
		return Output{}, err
	}
	defer release()
	switch operation.Kind {
	case OpRead:
		releaseDocument, err := e.acquireDocument(ctx)
		if err != nil {
			return Output{}, err
		}
		defer releaseDocument()
	case OpLSP, OpMCP, OpDebug:
		select {
		case e.integration <- struct{}{}:
			defer func() { <-e.integration }()
		default:
			return Output{}, denied("language server is busy")
		}
	}
	if operation, err = e.translateOperation(operation); err != nil {
		return Output{}, err
	}
	timeout := operationTimeout(operation)
	cacheReads := e.container == nil && operation.Kind == OpRead
	capture, err := prepareJobCapture(&operation, e.output)
	if err != nil {
		return Output{}, err
	}
	if capture != nil {
		defer func() {
			if closeErr := capture.close(); closeErr != nil {
				err = errors.Join(err, closeErr)
			}
		}()
	}
	data, err := json.Marshal(workerRequest{e.workerProfile(cacheReads), operation}, json.Deterministic(true))
	if err != nil {
		return Output{}, failed(err.Error())
	}
	requests, err := privateDirectory("", "spore-request-")
	if err != nil {
		return Output{}, err
	}
	defer cleanup.RemoveAll(requests)
	request := join(requests, "request.json")
	if err := os.WriteFile(request, data, 0o600); err != nil {
		return Output{}, err
	}
	empty, err := privateDirectory("", "spore-empty-")
	if err != nil {
		return Output{}, err
	}
	defer cleanup.RemoveAll(empty)
	run := func() (Output, error) {
		if e.container != nil {
			masks, _, err := e.secretMasks(true)
			if err != nil {
				return Output{}, err
			}
			return e.container.execute(ctx, e.life.context, &e.profile, containerRun{
				worker: e.worker, output: e.output, request: request, empty: empty,
				masks: masks.hidden, timeoutMS: timeout, quota: e.quota.Request,
			})
		}
		inner := []string{"--ro-bind", request, sandboxRequest, "--ro-bind", e.worker, "/spore-worker"}
		if cacheReads {
			inner = append(inner, "--bind", e.documents, sandboxDocuments)
		}
		inner = append(inner, "--chdir", "/workspace", "--", "/spore-worker", "--execution-worker")
		command, closeCommand, err := e.command(empty, inner...)
		if err != nil {
			return Output{}, err
		}
		defer closeCommand()
		roots := []string{e.output}
		if e.sessionTmp != "" {
			roots = append(roots, e.sessionTmp)
		}
		guard := startScratchGuard(ctx, e.profile.ScratchLimitMB*mib, roots, scratchCheckInterval)
		result, err := supervise(guard.ctx, e.life.context, command, supervision{
			timeoutMS:    timeout,
			visibleLimit: 1 << 20,
			limits:       e.profile.Limits,
			ceilingJob:   true,
		})
		return guard.finish(ctx, result, err)
	}
	var result Output
	if capture != nil {
		result, err = capture.run(run)
	} else {
		result, err = run()
	}
	if err != nil {
		return Output{}, err
	}
	return workerOutput(result)
}

func (e *bubblewrapEnvironment) acquireDocument(ctx context.Context) (func(), error) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	defer context.AfterFunc(e.life.context, cancel)()
	release, err := documents.Acquire(ctx)
	if err != nil {
		return nil, documentError(err)
	}
	return release, nil
}

// CodeSession starts a persistent worker in the sandbox.
func (e *bubblewrapEnvironment) CodeSession(runtime Runtime) (CodeSession, error) {
	done, err := e.life.enter()
	if err != nil {
		return nil, err
	}
	defer done()
	if e.container != nil {
		return nil, denied("persistent code workers need the bubblewrap runtime, and container backends refuse it")
	}
	release, err := e.ledger.acquire(e.quota.AggregateProcesses)
	if err != nil {
		return nil, err
	}
	empty, err := privateDirectory("", "spore-empty-")
	if err != nil {
		release()
		return nil, err
	}
	discard := func() {
		release()
		cleanup.RemoveAll(empty)
	}
	inner := append([]string{"--chdir", "/workspace", "--", runtime.program()}, runtime.launchArguments()...)
	// The list is read before the mounts, so a file between the two counts as new.
	hidden, err := e.hiddenFiles()
	if err != nil {
		discard()
		return nil, err
	}
	command, closeCommand, err := e.command(empty, inner...)
	if err != nil {
		discard()
		return nil, err
	}
	defer closeCommand()
	session, err := startCodeSession(e.life.context, runtime, command, discard)
	if err != nil {
		return nil, err
	}
	return maskedSession{session, e, hidden}, nil
}

// maskedSession is a code worker. Its mounts are fixed when it starts, so it
// stops when there is a secret that they do not hide.
type maskedSession struct {
	CodeSession
	environment *bubblewrapEnvironment
	hidden      []hiddenFile
}

func (s maskedSession) Run(ctx context.Context, code string, timeoutMS uint64) (Output, error) {
	hidden, err := s.environment.hiddenFiles()
	if err != nil {
		return Output{}, err
	}
	if slices.ContainsFunc(hidden, func(file hiddenFile) bool { return !slices.Contains(s.hidden, file) }) {
		s.Shutdown()
		return Output{}, denied("a secret file appeared or was replaced after this code worker started; reset the worker")
	}
	return s.CodeSession.Run(ctx, code, timeoutMS)
}

// hiddenFile is a mask and the host file that it covers.
type hiddenFile struct {
	mask  deniedMask
	stamp changeStamp
}

// hiddenFiles lists what a sandbox that starts now would hide. A file that is
// replaced loses its mount, so its stamp is part of the entry.
func (e *bubblewrapEnvironment) hiddenFiles() ([]hiddenFile, error) {
	masks, toolMasks, err := e.secretMasks(true)
	if err != nil {
		return nil, err
	}
	views := bindViews(append(e.mountArguments("", maskSet{}), e.toolchains.arguments()...))
	var files []hiddenFile
	for _, mask := range append(masks.hidden, toolMasks...) {
		var stamp changeStamp
		if host, ok := views.host(mask.path); ok {
			stamp, _ = stampOf(host)
		}
		// A mount covers its file until another file takes the name, and the
		// mounted inode cannot be used again. So the times do not matter.
		stamp.modified, stamp.changed = syscall.Timespec{}, syscall.Timespec{}
		files = append(files, hiddenFile{mask, stamp})
	}
	return files, nil
}

func workerText(text string) (string, bool) {
	cut := cutAt(text, workerResponseText)
	return cut, len(cut) != len(text)
}

// WorkerMain runs one operation inside the sandbox and prints the response.
func WorkerMain() error {
	data, err := os.ReadFile(sandboxRequest)
	if err != nil {
		return err
	}
	var request workerRequest
	if json.Unmarshal(data, &request, json.RejectUnknownMembers(true)) != nil {
		return denied("invalid worker request")
	}
	program, err := os.Executable()
	if err != nil {
		return err
	}
	ctx := context.Background()
	environment, err := (&DirectBackend{Worker: program}).Create(ctx, request.Profile)
	if err != nil {
		return err
	}
	defer cleanup.Call(environment.Shutdown)
	var response workerResponse
	if output, err := environment.Execute(ctx, request.Operation); err != nil {
		response.Error = err.Error()
	} else {
		var cutOut, cutErr bool
		output.Stdout, cutOut = workerText(output.Stdout)
		output.Stderr, cutErr = workerText(output.Stderr)
		output.Truncated = output.Truncated || cutOut || cutErr
		response.Output = &output
	}
	rendered, err := json.Marshal(response, json.Deterministic(true))
	if err != nil {
		return failed(err.Error())
	}
	_, err = fmt.Println(string(rendered))
	return err
}
