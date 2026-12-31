package harness

import "github.com/VBenevides/spore/internal/policy"

// ApprovalOffGuidance changes clarification behavior, not tool authority.
const ApprovalOffGuidance = `

<approval-off>
No one is available to answer routine questions. Complete authorized work autonomously and verify results.
Use safe, reversible defaults for nonessential choices. Report a blocker for missing credentials, destructive ambiguity, or a missing required target.
Do not invent essential answers. Approval off grants no extra authority. Keep PLAN, sandbox, path, network, billing, and host-inspection limits.
Stop when the task is complete or blocked. Cancellation and later user instructions still apply.
</approval-off>`

func approvalGuidance(config *Config) string {
	if config.ReadOnlyHost {
		return ""
	}
	mode, explicit := config.LaunchApprovalPolicy()
	if config.promptGuard != nil {
		mode = config.promptGuard.ApprovalPolicy()
	} else if !explicit {
		mode = LoadApprovalMode(config.StateDir)
	}
	if config.Yolo {
		mode = policy.ApprovalOff
	}
	if mode == policy.ApprovalOff {
		return ApprovalOffGuidance
	}
	return ""
}
