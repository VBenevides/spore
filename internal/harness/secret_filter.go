package harness

import (
	"slices"

	"github.com/VBenevides/spore/internal/harness/secrets"
)

// secretFilter covers the workspace, the other folders that the tools can read,
// and the credential files of the home folder.
func secretFilter(config *Config) *secrets.Filter {
	roots := slices.Concat(config.ReadOnlyRoots, config.AllWritableRoots(), secrets.HomeFiles())
	return secrets.NewFilter(config.Workspace, config.StateDir, roots...)
}
