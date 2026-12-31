// Package docs holds the documents that ship inside the binaries.
package docs

import _ "embed"

// StateLayout describes the state directory for the help text.
//
//go:embed state-layout.txt
var StateLayout string
