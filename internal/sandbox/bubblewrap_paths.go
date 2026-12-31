package sandbox

import (
	"fmt"
	"slices"
)

// hostEditPath returns the host path of a workspace or reference path that
// names its sandbox folder. Another path, or one with "..", is unchanged.
func (e *bubblewrapEnvironment) hostEditPath(path string) string {
	if slices.Contains(components(path), "..") {
		return path
	}
	if relative, ok := stripPrefix(path, "/workspace"); ok {
		return join(e.profile.Workspace, relative)
	}
	for index, root := range e.profile.ReadOnlyRoots {
		if relative, ok := stripPrefix(path, fmt.Sprintf("/references/%d", index)); ok {
			return join(root, relative)
		}
	}
	return path
}
