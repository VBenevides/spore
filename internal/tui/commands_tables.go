package tui

type CommandContext uint8

const (
	CommandContextChat CommandContext = iota
	CommandContextPicker
)

type CommandKind uint8

const (
	CommandKindNew CommandKind = iota
	CommandKindResume
	CommandKindModel
	CommandKindThinking
	CommandKindLogin
	CommandKindSettings
	CommandKindStorage
	CommandKindApiProxy
	CommandKindJobs
	CommandKindServices
	CommandKindAgents
	CommandKindAttach
	CommandKindClear
	CommandKindFs
	CommandKindHelp
	CommandKindProfiling
	CommandKindHotkeys
	CommandKindMode
	CommandKindApprovalPolicy
	CommandKindSandbox
	CommandKindSession
	CommandKindUsage
	CommandKindCompact
	CommandKindGoal
	CommandKindDelegate
	CommandKindSendQueue
	CommandKindSendSteer
	CommandKindAdhd
	CommandKindAccounts
	CommandKindBranch
	CommandKindRewind
	CommandKindTree
	CommandKindStats
	CommandKindBtw
	CommandKindRequest
	CommandKindExec
)

// CommandKinds lists every dispatch path except the diagnostic Stats entry, matching the reference table.
var CommandKinds = []CommandKind{
	CommandKindNew,
	CommandKindResume,
	CommandKindModel,
	CommandKindThinking,
	CommandKindLogin,
	CommandKindSettings,
	CommandKindStorage,
	CommandKindApiProxy,
	CommandKindJobs,
	CommandKindServices,
	CommandKindAgents,
	CommandKindAttach,
	CommandKindClear,
	CommandKindFs,
	CommandKindHelp,
	CommandKindProfiling,
	CommandKindHotkeys,
	CommandKindMode,
	CommandKindApprovalPolicy,
	CommandKindSandbox,
	CommandKindSession,
	CommandKindUsage,
	CommandKindCompact,
	CommandKindGoal,
	CommandKindDelegate,
	CommandKindSendQueue,
	CommandKindSendSteer,
	CommandKindAdhd,
	CommandKindAccounts,
	CommandKindBranch,
	CommandKindRewind,
	CommandKindTree,
	CommandKindBtw,
	CommandKindRequest,
	CommandKindExec,
}

type CommandSpec struct {
	Kind        CommandKind
	Name        string
	Usage       string
	Description string
	Context     CommandContext
	Aliases     []string
}

var CommandSpecs = []CommandSpec{
	{Kind: CommandKindNew, Name: "/new", Usage: "/new", Description: "Start a new session", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindResume, Name: "/resume", Usage: "/resume [SESSION]", Description: "Resume a saved session", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindModel, Name: "/model", Usage: "/model [PROVIDER MODEL]", Description: "Select or add a model", Context: CommandContextChat, Aliases: []string{"/models"}},
	{Kind: CommandKindThinking, Name: "/thinking", Usage: "/thinking [level|default]", Description: "Cycle or set the model thinking level", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindLogin, Name: "/login", Usage: "/login [PROVIDER]", Description: "Log in to a provider", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindApiProxy, Name: "/api-proxy", Usage: "/api-proxy {configure,set name=value...,status,log,enable,disable}", Description: "Configure or control the local API proxy", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindSettings, Name: "/settings", Usage: "/settings", Description: "Open settings", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindStorage, Name: "/storage", Usage: "/storage [clean]", Description: "Open storage settings or remove old state now", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindJobs, Name: "/jobs", Usage: "/jobs", Description: "List background jobs across sessions", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindServices, Name: "/services", Usage: "/services", Description: "List long-running services across sessions", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindAgents, Name: "/agents", Usage: "/agents", Description: "Inspect delegated agents across sessions", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindAttach, Name: "/attach", Usage: "/attach [PATH]", Description: "Attach a path to the next prompt; no path clears pending attachments", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindClear, Name: "/clear", Usage: "/clear", Description: "Clear the composer without sending a prompt", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindFs, Name: "/fs", Usage: "/fs [PATH]", Description: "Insert a quoted path into the composer, or append it to a prompt", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindProfiling, Name: "/profiling", Usage: "/profiling", Description: "Show the last 20 startup attempts and their timings", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindHelp, Name: "/help", Usage: "/help", Description: "Show this command table", Context: CommandContextChat, Aliases: []string{"/?"}},
	{Kind: CommandKindHotkeys, Name: "/hotkeys", Usage: "/hotkeys", Description: "Show the active keyboard shortcuts", Context: CommandContextChat, Aliases: []string{"/keys"}},
	{Kind: CommandKindMode, Name: "/mode", Usage: "/mode [plan|exec]", Description: "Show or set PLAN/EXEC tool mode", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindApprovalPolicy, Name: "/approval-policy", Usage: "/approval-policy [status|off|lax|strict|profile]", Description: "Show or set the approval policy, or read the command profile", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindSandbox, Name: "/sandbox", Usage: "/sandbox [status|none|bubblewrap|docker|podman|default]", Description: "Show or set the sandbox backend of this session", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindSession, Name: "/session", Usage: "/session [delete|trash]", Description: "Show session info, delete this session, or restore from project trash", Context: CommandContextChat, Aliases: []string{"/status"}},
	{Kind: CommandKindUsage, Name: "/usage", Usage: "/usage", Description: "Show every signed-in account's quota, reset, and status", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindCompact, Name: "/compact", Usage: "/compact", Description: "Summarize older interactions now", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindGoal, Name: "/goal", Usage: "/goal [set OBJECTIVE|select [NAME]|save NAME|update NAME OBJECTIVE|delete NAME|list|status|pause|resume|clear]", Description: "Start, select, save, edit, list, pause, resume, or clear durable goals", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindDelegate, Name: "/delegate", Usage: "/delegate [on|off|status]", Description: "Toggle delegated sub-agents", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindSendQueue, Name: "/send-queue", Usage: "/send-queue [always]", Description: "Queue this message, or make Enter queue with always", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindSendSteer, Name: "/send-steer", Usage: "/send-steer [always]", Description: "Steer with this message, or make Enter steer with always", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindAdhd, Name: "/adhd", Usage: "/adhd [on|off|status]", Description: "Toggle ADHD-friendly output rules for subsequent turns", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindAccounts, Name: "/accounts", Usage: "/accounts [provider]", Description: "Manage provider accounts and active identity", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindBranch, Name: "/branch", Usage: "/branch [NAME]", Description: "Fork at the current page and switch to the new branch", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindRewind, Name: "/rewind", Usage: "/rewind [PAGE]", Description: "Fork at an earlier page and switch to the new branch", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindTree, Name: "/tree", Usage: "/tree", Description: "Browse session pages and branches", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindStats, Name: "/stats", Usage: "/stats", Description: "Show process and journal memory for this instance", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindBtw, Name: "/btw", Usage: "/btw QUESTION", Description: "Ask a detached side question without entering context", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindExec, Name: "/exec", Usage: "/exec COMMAND (or !COMMAND)", Description: "Run a shell command with the agent's environment and sandbox", Context: CommandContextChat, Aliases: nil},
	{Kind: CommandKindRequest, Name: "/request", Usage: "/request TEXT", Description: "Save a detached FEAT/BUG request document", Context: CommandContextChat, Aliases: nil},
}
var Commands = func() []string {
	names := make([]string, len(CommandSpecs))
	for i, spec := range CommandSpecs {
		names[i] = spec.Name
	}
	return names
}()

type HotkeySpec struct{ Context, Keys, Action string }

var Hotkeys = []HotkeySpec{
	{Context: "Global", Keys: "Ctrl+D", Action: "exit with an empty composer; delete the character right when the composer has text"},
	{Context: "Global", Keys: "Ctrl+C", Action: "cancel the active turn or clear typed input; press three times within 1.5 s on an idle empty composer to quit"},
	{Context: "Global", Keys: "Esc", Action: "cancel or clear input; close a menu or panel"},
	{Context: "Chat", Keys: "Enter", Action: "send the prompt"},
	{Context: "Chat", Keys: "Alt+Enter", Action: "steer the active turn now; send normally when idle"},
	{Context: "Chat", Keys: "Shift+Enter / Ctrl+J", Action: "insert a newline"},
	{Context: "Chat", Keys: "Up / Down", Action: "browse input history; move by line when the composer is multiline"},
	{Context: "Chat", Keys: "PageUp / PageDown", Action: "scroll the transcript"},
	{Context: "Chat", Keys: "Tab", Action: "complete a unique slash command"},
	{Context: "Chat", Keys: "Ctrl+O", Action: "toggle the focused block's details"},
	{Context: "Chat", Keys: "Ctrl+T", Action: "toggle the task board"},
	{Context: "Chat", Keys: "Ctrl+G", Action: "open the session page/branch tree"},
	{Context: "Chat", Keys: "Ctrl+S", Action: "toggle the current page favorite"},
	{Context: "Chat", Keys: "Alt+Left/Right, Alt+H/L", Action: "previous or next page"},
	{Context: "Chat", Keys: "Ctrl+Alt+Left/Right, Ctrl+Alt+H/L", Action: "previous or next favorite"},
	{Context: "Chat", Keys: "Alt+End", Action: "return to the latest page"},
	{Context: "Chat", Keys: "Ctrl+N / Ctrl+P", Action: "next or previous page chunk"},
	{Context: "Composer", Keys: "Ctrl+A / Home, Ctrl+E / End", Action: "move to the start or end of the current line"},
	{Context: "Composer", Keys: "Ctrl+B / Left, Ctrl+F / Right", Action: "move one character left or right"},
	{Context: "Composer", Keys: "Alt+B / Ctrl+Left, Alt+F / Ctrl+Right", Action: "move one word left or right (letters, digits, and _ are word characters)"},
	{Context: "Output", Keys: "Ctrl+Home / Ctrl+End", Action: "scroll the transcript to its first or latest line"},
	{Context: "Composer", Keys: "Ctrl+Alt+Home / Ctrl+Alt+End", Action: "move to the start or end of the whole composer"},
	{Context: "Composer", Keys: "Backspace, Delete / Ctrl+D", Action: "delete one character left or right"},
	{Context: "Composer", Keys: "Ctrl+W / Ctrl+Backspace / Alt+Backspace", Action: "delete the word left into the kill buffer"},
	{Context: "Composer", Keys: "Alt+D / Ctrl+Delete", Action: "delete the word right into the kill buffer"},
	{Context: "Composer", Keys: "Ctrl+U, Ctrl+K", Action: "delete from the cursor to the line start or end into the kill buffer"},
	{Context: "Composer", Keys: "Ctrl+Y", Action: "copy the selection to the clipboard, or yank the kill buffer when nothing is selected"},
	{Context: "Chat", Keys: "Shift+Tab", Action: "cycle the model's supported thinking levels"},
	{Context: "Composer", Keys: "Ctrl+Z, Ctrl+Shift+Z", Action: "undo or redo the last text change"},
	{Context: "Picker", Keys: "Up/Down, PageUp/PageDown, Home/End", Action: "move the selection"},
	{Context: "Picker", Keys: "Enter, /, a, Backspace", Action: "choose, search, add a model, or edit search"},
	{Context: "Login", Keys: "Ctrl+O / Ctrl+X", Action: "open or copy the authorization URL"},
	{Context: "Settings", Keys: "Tab, Left/Right, Up/Down, /, Enter, m, l, Esc", Action: "focus, switch tabs, select, search, edit, models, login, close"},
	{Context: "Approval / question", Keys: "Ctrl+Y, Ctrl+A / Ctrl+Shift+Y, Ctrl+N, Ctrl+C, Esc, Tab", Action: "allow once, allow always, deny, cancel, or edit a custom answer"},
}
