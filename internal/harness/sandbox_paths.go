package harness

import (
	"fmt"

	"github.com/VBenevides/spore/internal/policy"
)

// sandboxPaths lists the folder names that an isolating sandbox gives the
// model. The guard must judge each one as the host folder behind it.
func sandboxPaths(workspace string, references []string) []policy.SandboxPath {
	paths := []policy.SandboxPath{{Inside: "/workspace", Host: workspace}}
	for index, root := range references {
		paths = append(paths, policy.SandboxPath{Inside: fmt.Sprintf("/references/%d", index), Host: root})
	}
	// The sandbox keeps its captures here.
	return append(paths, policy.SandboxPath{Inside: "/output"})
}
