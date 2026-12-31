package protocol

import (
	"strings"
	"testing"
)

func TestDiscoverResourcesContentScopeIsHostOnly(t *testing.T) {
	if Kind("resource_loading_enabled") != "read-only" || Group("resource_loading_enabled") != "AI Capabilities" {
		t.Fatal("missing host-only resource-loading metadata")
	}
	for _, raw := range []string{"true", "false", "null", `"false"`} {
		if err := settingChange("resource_loading_enabled", raw).Validate(); err == nil {
			t.Fatal("settings API changed host-only content access", raw)
		}
	}
}

func TestDiscoverResourcesReadableOutput(t *testing.T) {
	for _, test := range []struct{ raw, want string }{
		{`{"type":"Resource","results":[{"name":"review","kind":"skill","description":"Review code"}],"catalog_scope":"host-selected resources"}`, "1 matching resource(s) · host-selected resources\nreview\n    Review code"},
		{`{"type":"Tool","results":[],"catalog_scope":"current session only"}`, "0 matching tool(s) · current session only"},
		{`{"name":"review","kind":"prompt","text":"Hello {{name}}"}`, "text: Hello {{name}}"},
		{`{"name":"browser_use","parameters":{"properties":{"action":{"type":"string"}}}}`, "action: string"},
	} {
		got, ok := ReadableOutput("discover_resources", test.raw)
		if !ok || !strings.Contains(got, test.want) {
			t.Error(got, test.want, ok)
		}
	}
	if _, ok := ReadableOutput("discover_resources", "not json"); ok {
		t.Fatal("accepted invalid JSON")
	}
}
