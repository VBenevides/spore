package harness

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestForceHostInspectionRestrictsConfiguredAuthority(t *testing.T) {
	config := isolatedStateConfig(t)
	mode := policy.PermissionPermissive
	config.DelegationEnabled, config.MaxSubagents, config.Mode, config.PermissionMode = true, 4, policy.ModeExec, &mode
	config.ToolApprovals, config.Tools = true, []string{"read", "write", "bash"}
	config.WebNetwork, config.SandboxNetwork, config.AutoResume, config.DeferOptionalTools = true, true, true, true
	config.SandboxSSHAgent = true
	image, model, endpoint := "local/runtime:reviewed", "test-model", "https://example.invalid/v1"
	config.ContainerImage, config.Model, config.Endpoint = &image, &model, &endpoint
	config.Modules = []string{"example"}
	config.PostEditDiagnostics = map[string]DiagnosticServer{"rust": {Configuration: "rust-analyzer", Server: "rls", Language: "rust"}}
	config.BackgroundChecks = map[string]BackgroundCheck{"test": {Configuration: "cargo", Command: "cargo test", Inputs: []string{"Cargo.toml"}, TimeoutMS: 1000}}
	config.Permissions.BashAllow, config.Permissions.BashDeny = []string{"custom-allow*"}, []string{"custom-deny*"}
	config.ForceReadOnlyHost("audit")
	if !config.ReadOnlyHost || config.ReadOnlyReason == nil || *config.ReadOnlyReason != "audit" || config.Backend != "none" || config.ContainerImage != nil || config.DelegationEnabled || config.MaxSubagents != 1 || config.Mode != policy.ModePlan || config.PermissionMode == nil || *config.PermissionMode != policy.PermissionStrict || config.ToolApprovals {
		t.Fatal("inspection authority not restricted", config)
	}
	if !reflect.DeepEqual(config.Tools, []string{"read", "inspect"}) || len(config.Modules) != 0 || len(config.PostEditDiagnostics) != 0 || len(config.BackgroundChecks) != 0 || config.WebNetwork || config.SandboxNetwork || config.SandboxSSHAgent || config.AutoResume || config.DeferOptionalTools {
		t.Fatal("inspection retained active features")
	}
	if config.Model == nil || *config.Model != model || config.Endpoint == nil || *config.Endpoint != endpoint {
		t.Fatal("inspection changed model selection")
	}
	p := config.Permissions
	if p.OutsideRead != policy.GuardAllow || p.OutsideWrite != policy.GuardDeny || p.OutsideShell != policy.GuardDeny || p.BashDefault != policy.GuardDeny || len(p.BashAllow) != 0 || !reflect.DeepEqual(p.BashDeny, []string{"custom-deny*"}) || p.ProtectedRead != policy.GuardDeny || p.ProtectedWrite != policy.GuardDeny {
		t.Fatal("inspection permission changes differ", p)
	}
	required := []string{".ssh/**", ".aws/**", ".azure/**", ".kube/**", ".gnupg/**", ".netrc", ".npmrc", ".pypirc", ".git-credentials", ".bash_history", ".zsh_history", ".python_history", ".docker/config.json", ".config/gh/**", ".config/gcloud/**", ".mozilla/**", ".config/google-chrome/**", ".config/chromium/**", ".config/BraveSoftware/**", ".local/share/keyrings/**", ".env", ".env.*", "**/.env", "**/.env.*", "**/credentials.toml"}
	for _, pattern := range required {
		if !slices.Contains(p.ProtectedPaths, pattern) {
			t.Fatal("missing protected pattern", pattern)
		}
	}
	seen := map[string]bool{}
	for _, pattern := range p.ProtectedPaths {
		if seen[pattern] {
			t.Fatal("duplicate protected pattern", pattern)
		}
		seen[pattern] = true
	}
}

func TestInspectionConfigAcceptsInspectButRejectsUnknownTools(t *testing.T) {
	config := isolatedStateConfig(t)
	config.Tools = []string{"read", "inspect"}
	must(t, config.Validate())
	config.Tools = append(config.Tools, "definitely_not_a_tool")
	if err := config.Validate(); err == nil || err.Error() != "unknown or duplicate built-in tool" {
		t.Fatal(err)
	}
}

func TestForcedStateInsideWorkspaceRemainsPrivate(t *testing.T) {
	config := isolatedStateConfig(t)
	config.Backend = "bubblewrap"
	config.StateDir = config.Workspace
	if err := config.PrepareState(); err == nil || err.Error() != "state and credentials cannot be inside mounted project roots" {
		t.Fatal("normal workspace accepted embedded state", err)
	}
	config = isolatedStateConfig(t)
	config.StateDir = config.Workspace
	config.ForceReadOnlyHost("test")
	must(t, config.PrepareState())
	if config.StateDir != config.Workspace {
		t.Fatal("inspection moved state")
	}
	info, err := os.Stat(config.StateDir)
	must(t, err)
	if info.Mode().Perm()&0o077 != 0 {
		t.Fatal("state directory is public", info.Mode())
	}
}

func TestInspectionGuardProtectsStateAndCredentialPaths(t *testing.T) {
	config := isolatedStateConfig(t)
	config.StateDir = filepath.Join(config.Workspace, ".spore")
	config.ForceReadOnlyHost("test")
	must(t, config.PrepareState())
	p := config.GuardPolicy()
	if p.OutsideRead != policy.GuardAllow || p.OutsideWrite != policy.GuardDeny || p.OutsideShell != policy.GuardDeny || p.BashDefault != policy.GuardDeny || len(p.BashAllow) != 0 || p.ProtectedRead != policy.GuardDeny || p.ProtectedWrite != policy.GuardDeny {
		t.Fatal(p)
	}
	absolute := config.StateDir
	for _, pattern := range []string{absolute, absolute + "/**", ".spore", ".spore/**", ".ssh/**", ".aws/**", ".bash_history", "**/.env", "**/credentials.toml"} {
		if !slices.Contains(p.ProtectedPaths, pattern) {
			t.Fatal("missing protected pattern", pattern)
		}
	}
	seen := map[string]bool{}
	for _, pattern := range p.ProtectedPaths {
		if seen[pattern] {
			t.Fatal("duplicate protected pattern", pattern)
		}
		seen[pattern] = true
	}
}

func TestInspectionGuardDeniesSecretsAsksHistoryAndAllowsSources(t *testing.T) {
	root, err := os.MkdirTemp("/tmp", "spore-inspection-")
	must(t, err)
	defer func() { testutil.Check(t, os.RemoveAll(root)) }()
	config := DefaultConfig()
	config.Workspace, config.StateDir = filepath.Join(root, "workspace"), filepath.Join(root, "workspace", ".spore")
	must(t, os.MkdirAll(config.Workspace, 0o700))
	config.ForceReadOnlyHost("test")
	must(t, config.PrepareState())
	for path, text := range map[string]string{"src/main.go": "package main\n", ".ssh/id_rsa": "secret\n", ".env": "TOKEN=secret\n", ".bash_history": "secret\n", ".spore/auth/auth.json": "{}\n"} {
		target := filepath.Join(config.Workspace, path)
		must(t, os.MkdirAll(filepath.Dir(target), 0o700))
		must(t, os.WriteFile(target, []byte(text), 0o600))
	}
	guard, err := policy.NewGuard(config.GuardPolicy())
	must(t, err)
	guard.SetApprovalPolicy(policy.ApprovalStrict)
	for _, row := range []struct {
		path string
		want policy.GuardAction
	}{
		{".spore/auth/auth.json", policy.GuardDeny}, {".ssh/id_rsa", policy.GuardDeny}, {".env", policy.GuardDeny}, {".bash_history", policy.GuardAsk}, {"src/main.go", policy.GuardAllow},
	} {
		decision := guard.CheckFileTool("read", map[string]any{"path": filepath.Join(config.Workspace, row.path)})
		if decision.Action != row.want {
			t.Fatal(row.path, decision, row.want)
		}
	}
}

func TestSystemPromptExplainsOnlyForcedInspection(t *testing.T) {
	config := isolatedStateConfig(t)
	must(t, EnsureLayout(config.StateDir))
	normal, err := SystemPrompt(&config)
	must(t, err)
	if strings.Contains(normal, "HOST INSPECTION MODE") {
		t.Fatal("normal prompt claims host inspection")
	}
	config.ForceReadOnlyHost("policy test")
	forced, err := SystemPrompt(&config)
	must(t, err)
	if !strings.Contains(forced, "HOST INSPECTION MODE") || !strings.Contains(forced, "Reason this session is read-only: policy test.") {
		t.Fatal("inspection explanation missing")
	}
}

func TestContainerConfigRequiresReviewedLocalImage(t *testing.T) {
	defaults := DefaultConfig()
	if defaults.Backend != "bubblewrap" || defaults.ContainerImage != nil {
		t.Fatal("container defaults changed")
	}
	for _, backend := range []string{"docker", "podman"} {
		t.Run(backend, func(t *testing.T) {
			config := DefaultConfig()
			config.Backend = backend
			if err := config.Validate(); err == nil {
				t.Fatal("container without image accepted")
			}
			image := "local/runtime:reviewed"
			config.ContainerImage = &image
			must(t, config.Validate())
			data, err := json.Marshal(config)
			must(t, err)
			var restored Config
			must(t, json.Unmarshal(data, &restored))
			if restored.Backend != backend || restored.ContainerImage == nil || *restored.ContainerImage != image {
				t.Fatal("container selection lost")
			}
			image = "image; unexpected-command"
			if err := config.Validate(); err == nil {
				t.Fatal("shell-like image reference accepted")
			}
		})
	}
}
