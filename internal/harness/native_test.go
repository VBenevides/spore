package harness

import (
	"crypto/sha256"
	"fmt"
	"slices"
	"testing"

	hostsource "github.com/VBenevides/spore/internal"
	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/policy"
)

func TestNativeManifestSourceIdentity(t *testing.T) {
	config := promptFixture(t)
	regular, _ := parseObject(NativeManifest(&config))
	if got, _ := objectString(regular, "host_source_sha256"); got != hostsource.SHA256() {
		t.Fatal("wrong source identity")
	}
	if got, _ := objectString(regular, "host_source_schema"); got != "spore-go-host-source-v1" {
		t.Fatal("missing Go identity domain")
	}
	if _, ok := regular["implementation"]; ok {
		t.Fatal("regular build described as slim")
	}
	config.AgentBackend.Preset = agent.SourceSlim
	sdk := "ignored.js"
	config.AgentBackend.PiSDK = &sdk
	slim, _ := parseObject(NativeManifest(&config))
	if got, _ := objectString(slim, "implementation"); got != "go-pi-v1" {
		t.Fatal("wrong implementation")
	}
	if got, _ := objectString(slim, "pi_contract_sha256"); got != fmt.Sprintf("%x", sha256.Sum256(NativeAssets(&config))) {
		t.Fatal("wrong contract digest")
	}
	if string(slim["node_required"]) != "false" {
		t.Fatal("unexpected node dependency")
	}
	if string(slim["pi_sdk_ignored"]) != "true" {
		t.Fatal("SDK not ignored")
	}
	if got, _ := objectString(slim, "session_state"); got != "Go provider projection in host journal; history-prefix verified on restore" {
		t.Fatal("wrong projection contract")
	}
}

func TestNativeAssetsFilterExecToolsInPlanMode(t *testing.T) {
	config := promptFixture(t)
	config.Mode = policy.ModePlan
	config.Tools = []string{"read", "bash", "write", "edit", "search"}
	data, _ := parseObject(NativeAssets(&config))
	names, _ := objectArray(data, "selected_tools")
	got := []string{}
	for _, raw := range names {
		name, _ := valueString(raw)
		got = append(got, name)
	}
	// The contract advertises no execution tools in plan mode.
	if !slices.Equal(got, []string{"read", "search"}) {
		t.Fatalf("execution tools exposed: %v", got)
	}
	text, err := NativeFullPrompt(&config)
	if err != nil || text == "" {
		t.Fatal(err)
	}
	if _, err := NativeSection(&config, "missing-section"); err == nil {
		t.Fatal("missing section accepted")
	}
}
