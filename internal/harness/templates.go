package harness

import _ "embed"

//go:embed templates/request-feature.md
var requestFeatureTemplate string

//go:embed templates/request-bugfix.md
var requestBugfixTemplate string
