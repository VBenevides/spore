// Package spore holds the product version. The VERSION file is its only source.
package spore

import (
	_ "embed"
	"strings"
)

//go:embed VERSION
var versionFile string

// Version is the product version.
var Version = strings.TrimSpace(versionFile)
