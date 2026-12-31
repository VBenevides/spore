package sandbox

import (
	"fmt"
	"io"
	"os/exec"
	"sync"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
)

// watchdogScript reads "+ group" and "- group" lines. The pipe closes when
// Spore exits for any reason. The script then kills each group that is left.
const watchdogScript = `live=""
while read -r op group; do
  case $op in
    +) live="$live $group" ;;
    -) rest=""
       for item in $live; do [ "$item" = "$group" ] || rest="$rest $item"; done
       live=$rest ;;
  esac
done
for item in $live; do kill -KILL "-$item" 2>/dev/null; done`

var watchdog struct {
	sync.Mutex
	input io.WriteCloser
}

func startWatchdog() (io.WriteCloser, error) {
	command := exec.Command("/bin/sh", "-c", watchdogScript)
	command.Env = []string{}
	command.Dir = "/"
	// Its own group: a terminal signal to Spore must not stop it.
	command.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	input, err := command.StdinPipe()
	if err != nil {
		return nil, err
	}
	if err := command.Start(); err != nil {
		return nil, err
	}
	go func() { cleanup.Report(command.Wait()) }()
	return input, nil
}

// watch registers a process group. The result removes it.
func watch(group int) (func(), error) {
	watchdog.Lock()
	defer watchdog.Unlock()
	var err error
	// The second attempt replaces a watchdog that something killed.
	for range 2 {
		if watchdog.input == nil {
			if watchdog.input, err = startWatchdog(); err != nil {
				break
			}
		}
		if _, err = fmt.Fprintf(watchdog.input, "+ %d\n", group); err == nil {
			input := watchdog.input
			return func() {
				watchdog.Lock()
				defer watchdog.Unlock()
				_, err := fmt.Fprintf(input, "- %d\n", group)
				cleanup.Report(err)
			}, nil
		}
		cleanup.Close(watchdog.input)
		watchdog.input = nil
	}
	return nil, failed("cannot watch the process group: " + err.Error())
}
