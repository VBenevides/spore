package computeruse

import (
	"os/exec"
	"testing"
)

// The helper tests use a fake Playwright module and start no browser.
func TestBrowserHelper(t *testing.T) {
	node, err := exec.LookPath("node")
	if err != nil {
		t.Skip("node is not installed")
	}
	if output, err := exec.Command(node, "--test", "helper/browser-helper.test.mjs").CombinedOutput(); err != nil {
		t.Fatalf("%v\n%s", err, output)
	}
}
