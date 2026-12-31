package computeruse

import _ "embed"

// BrowserHelper is the Playwright helper that the browser extension runs.
//
//go:embed helper/browser-helper.mjs
var BrowserHelper []byte
