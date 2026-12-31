// Native prompt assets. Host policy stays outside the component contract.
package harness

import (
	"crypto/sha256"
	"encoding/json/jsontext"
	"fmt"

	hostsource "github.com/VBenevides/spore/internal"
	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
)

// NativeAssets selects the embedded slim contract for the effective tool set.
func NativeAssets(config *Config) jsontext.Value {
	cwd := "/workspace"
	if config.Backend == "none" {
		cwd = config.Workspace
	}
	tools := []string{}
	for _, name := range config.EffectiveTools() {
		if config.Mode == policy.ModeExec || name == "read" || name == "search" || name == "ast_search" || name == "inspect" {
			tools = append(tools, name)
		}
	}
	return agent.PiAssets(cwd, tools)
}

// NativeManifest records the implementation and its build-time source identity.
// Go intentionally invalidates Rust source identities and cached prefixes.
func NativeManifest(config *Config) jsontext.Value {
	manifest, _ := parseObject(config.AgentBackend.Resolved(models.Version))
	manifest["host_source_sha256"] = mustJSON(hostsource.SHA256())
	manifest["host_source_schema"] = mustJSON(hostsource.Schema)
	manifest["host_source_inputs"] = mustJSON(hostsource.Paths())
	if config.AgentBackend.UsesSlim() {
		assets := NativeAssets(config)
		data, _ := parseObject(assets)
		manifest["pi_contract_sha256"] = mustJSON(fmt.Sprintf("%x", sha256.Sum256(assets)))
		manifest["implementation"] = mustJSON("go-pi-v1")
		manifest["node_required"] = mustJSON(false)
		manifest["pi_sdk_ignored"] = mustJSON(config.AgentBackend.PiSDK != nil)
		manifest["pi_source_sha256"] = data["source_sha256"].Clone()
		slimLoop := config.AgentBackend.Source("agent_loop") == agent.SourceSlim
		loop, state, retry := "spore-agent.Engine", "spore session journal", "Spore"
		if slimLoop {
			loop = "spore-slim loop (Go), no Node or SDK runtime"
			state = "Go provider projection in host journal; history-prefix verified on restore"
			retry = "spore-slim loop, single provider_retries budget, exponential backoff"
		}
		owner := "Spore"
		if config.AgentBackend.Source("context") == agent.SourceSlim {
			owner = "spore-slim context pass, shared host thresholds and retention"
			if slimLoop {
				owner = "spore-slim background compaction, shared host thresholds and retention"
			}
		}
		manifest["loop_runtime"] = mustJSON(loop)
		manifest["session_state"] = mustJSON(state)
		manifest["retry_owner"] = mustJSON(retry)
		manifest["context_owner"] = mustJSON(owner)
		manifest["host_adapters"] = mustJSON([]string{"authorization", "approvals", "sandbox", "verified_edits", "text_only_tools"})
	}
	return mustJSON(manifest)
}

// NativeFullPrompt returns the selected embedded system prompt.
func NativeFullPrompt(config *Config) (string, error) {
	data, _ := parseObject(NativeAssets(config))
	if text, ok := objectString(data, "system"); ok {
		return text, nil
	}
	return "", fmt.Errorf("the embedded Spore system prompt is unavailable")
}

// NativeSection returns one selected embedded prompt section.
func NativeSection(config *Config, name string) (string, error) {
	data, _ := parseObject(NativeAssets(config))
	sections, _ := objectObject(data, "sections")
	if text, ok := objectString(sections, name); ok {
		return text, nil
	}
	return "", fmt.Errorf("the embedded Spore section %s is unavailable", name)
}
