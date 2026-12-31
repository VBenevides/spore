package sandbox

import (
	"context"
	"encoding/hex"
	"fmt"
	"os"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	containerPIDs        = 128
	containerMemoryBytes = 1 << 30
	containerCPUMillis   = 1000
	containerTmpBytes    = 64 << 20
	containerHomeBytes   = 16 << 20
)

var nextContainer atomic.Uint64

// containerRuntime runs one operation in a new Docker or Podman container.
type containerRuntime struct {
	engine, image string
	program       string // a test replaces the engine program

	mu     sync.Mutex
	pinned string
}

// ValidateContainerRuntime checks the backend name and explicit image form.
func ValidateContainerRuntime(engine, image string) error {
	_, err := newContainerRuntime(engine, image)
	return err
}

func newContainerRuntime(engine, image string) (*containerRuntime, error) {
	if engine != "docker" && engine != "podman" {
		return nil, denied("unsupported container runtime")
	}
	valid := image != "" && len(image) <= 256 && !strings.HasPrefix(image, "-")
	for _, b := range []byte(image) {
		valid = valid && (b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9' || strings.IndexByte("/._:@-", b) >= 0)
	}
	if !valid {
		return nil, denied("invalid explicit local container image")
	}
	return &containerRuntime{engine: engine, image: image}, nil
}

// command runs the engine with a clean environment and a fixed local daemon.
func (r *containerRuntime) command(arguments ...string) *exec.Cmd {
	program := r.program
	if program == "" {
		program = "/usr/bin/" + r.engine
	}
	environment := []string{"PATH=/usr/bin:/bin"}
	if r.engine == "docker" {
		arguments = append([]string{"--host", "unix:///var/run/docker.sock"}, arguments...)
	} else {
		for _, key := range []string{"HOME", "XDG_RUNTIME_DIR"} {
			if value, ok := os.LookupEnv(key); ok {
				environment = append(environment, key+"="+value)
			}
		}
	}
	command := exec.Command(program, arguments...)
	command.Env = environment
	return command
}

func (r *containerRuntime) call(ctx, lifetime context.Context, arguments ...string) (Output, error) {
	return supervise(ctx, lifetime, r.command(arguments...), supervision{timeoutMS: 5000, visibleLimit: 4096})
}

// pinImage resolves the image name once. A name that later points to another
// image is refused.
func (r *containerRuntime) pinImage(ctx, lifetime context.Context) (string, error) {
	r.mu.Lock()
	selected := r.pinned
	r.mu.Unlock()
	if selected == "" {
		selected = r.image
	}
	inspected, err := r.call(ctx, lifetime, "image", "inspect", "--format", "{{.Id}}", selected)
	if err != nil {
		return "", err
	}
	image := strings.TrimSpace(inspected.Stdout)
	hash, found := strings.CutPrefix(image, "sha256:")
	if _, err := hex.DecodeString(hash); inspected.ExitCode != 0 || !found || len(hash) != 64 || err != nil {
		return "", denied("container image is unavailable locally; no pull or backend fallback was attempted")
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.pinned != "" && r.pinned != image {
		return "", denied("container image identity changed")
	}
	r.pinned = image
	return image, nil
}

func limitArguments(quota QuotaRequest) []string {
	memory, millis := uint64(containerMemoryBytes), uint32(containerCPUMillis)
	if quota.MemoryBytes != nil {
		memory = *quota.MemoryBytes
	}
	if quota.CPUMillis != nil {
		millis = *quota.CPUMillis
	}
	return []string{
		"--pids-limit", strconv.Itoa(containerPIDs),
		"--memory", strconv.FormatUint(memory, 10),
		"--cpus", strconv.FormatFloat(float64(millis)/1000, 'f', 3, 64),
	}
}

func tmpfsArguments(quota QuotaRequest) []string {
	tmp := uint64(containerTmpBytes)
	if quota.TmpBytes != nil {
		tmp = *quota.TmpBytes
	}
	return []string{
		"--tmpfs", fmt.Sprintf("/tmp:rw,nosuid,nodev,size=%d,mode=1777", tmp),
		"--tmpfs", fmt.Sprintf("/home/agent:rw,nosuid,nodev,size=%d,mode=1777", containerHomeBytes),
	}
}

// deniedMask hides one path of the container.
type deniedMask struct {
	path      string
	directory bool
}

type containerRun struct {
	worker, output, request, empty string
	masks                          []deniedMask
	timeoutMS                      uint64
	quota                          QuotaRequest
}

func mountArgument(source, destination string, readOnly bool) ([]string, error) {
	if strings.ContainsAny(source, ",\n\r") || strings.ContainsRune(source, 0) {
		return nil, denied("unsupported container mount path")
	}
	if strings.ContainsAny(destination, ",\n\r") {
		return nil, denied("unsupported container destination")
	}
	value := "type=bind,src=" + source + ",dst=" + destination
	if readOnly {
		value += ",readonly"
	}
	return []string{"--mount", value}, nil
}

func (r *containerRuntime) arguments(profile *Profile, run containerRun, name, image string) ([]string, error) {
	arguments := []string{
		"run", "--pull=never", "--rm", "--name", name, "--network=none",
		"--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
		"--stop-timeout=1", "--workdir=/workspace", "--entrypoint=/spore-worker",
	}
	arguments = append(arguments, limitArguments(run.quota)...)
	if r.engine == "podman" {
		arguments = append(arguments, "--userns=keep-id")
	}
	arguments = append(arguments, "--user", fmt.Sprintf("%d:%d", os.Geteuid(), os.Getegid()))
	arguments = append(arguments, tmpfsArguments(run.quota)...)
	arguments = append(arguments,
		"--env", "PATH=/usr/bin:/bin", "--env", "HOME=/home/agent",
		"--env", "TMPDIR=/tmp", "--env", "SPORE_OUTPUT_DIR=/output")
	type bind struct {
		source, destination string
		readOnly            bool
	}
	binds := []bind{
		{"/usr", "/usr", true},
		{profile.Workspace, "/workspace", false},
		{run.worker, "/spore-worker", true},
		{run.output, "/output", false},
		{run.request, "/run/spore-request.json", true},
	}
	for index, root := range profile.ReadOnlyRoots {
		binds = append(binds, bind{root, "/references/" + strconv.Itoa(index), true})
	}
	var views mountViews
	for _, item := range binds {
		views = append(views, mountPair{item.source, item.destination})
	}
	for _, mask := range run.masks {
		for _, found := range views.unlinked(mask) {
			source := "/dev/null"
			if found.directory {
				source = run.empty
			}
			binds = append(binds, bind{source, found.path, true})
		}
	}
	for _, item := range binds {
		mount, err := mountArgument(item.source, item.destination, item.readOnly)
		if err != nil {
			return nil, err
		}
		arguments = append(arguments, mount...)
	}
	return append(arguments, image, "--execution-worker"), nil
}

// execute runs the worker in a container and then checks that the container is
// gone.
func (r *containerRuntime) execute(ctx, lifetime context.Context, profile *Profile, run containerRun) (Output, error) {
	if profile.SSHAgent != "" {
		return Output{}, denied("SSH agent forwarding is unsupported by Docker/Podman: daemon-local socket mounts cannot be guaranteed")
	}
	image, err := r.pinImage(ctx, lifetime)
	if err != nil {
		return Output{}, err
	}
	name := fmt.Sprintf("spore-%d-%x-%d", os.Getpid(), time.Now().UnixNano(), nextContainer.Add(1))
	arguments, err := r.arguments(profile, run, name, image)
	if err != nil {
		return Output{}, err
	}
	result, runErr := supervise(ctx, lifetime, r.command(arguments...), supervision{
		timeoutMS:    run.timeoutMS,
		visibleLimit: 1 << 20,
		ceilingJob:   true,
	})
	// The cleanup runs also after a cancel.
	clean := context.Background()
	_, err = r.call(clean, clean, "rm", "--force", name)
	cleanup.Report(err)
	listed, err := r.call(clean, clean, "container", "ls", "--all", "--filter", "name="+name, "--format", "{{.Names}}")
	prefix := ""
	if runErr != nil {
		prefix = runErr.Error() + "; "
	}
	if err != nil {
		return Output{}, failed(prefix + "container cleanup verification failed: " + err.Error())
	}
	if listed.ExitCode != 0 || slices.Contains(strings.Split(listed.Stdout, "\n"), name) {
		if runErr == nil {
			return Output{}, failed("container cleanup could not be verified after execution")
		}
		return Output{}, failed(prefix + "container cleanup could not be verified")
	}
	return result, runErr
}
