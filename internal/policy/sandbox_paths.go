package policy

import "slices"

// SandboxPath is a folder under the name that a sandbox gives the model. An
// empty Host marks a private folder of the sandbox, which has no host rules.
type SandboxPath struct{ Inside, Host string }

// SetSandboxPaths makes the guard judge a sandbox path as its host folder. Call
// it before the guard is in use.
func (g *Guard) SetSandboxPaths(paths []SandboxPath) { g.sandbox = slices.Clone(paths) }

// hostSpelling replaces a sandbox folder name with its host folder. A path with
// ".." stays, because it can leave the folder inside the sandbox.
func (g *Guard) hostSpelling(path string) string {
	if slices.Contains(components(path), "..") {
		return path
	}
	for _, mount := range g.sandbox {
		if rest, ok := stripPathPrefix(path, mount.Inside); ok && mount.Host != "" {
			if rest == "" {
				return mount.Host
			}
			return joinPath(mount.Host, rest)
		}
	}
	return path
}

// sandboxPrivate reports a path in a private folder of the sandbox.
func (g *Guard) sandboxPrivate(path string) bool {
	return slices.ContainsFunc(g.sandbox, func(mount SandboxPath) bool {
		return mount.Host == "" && hasPathPrefix(path, mount.Inside)
	})
}
