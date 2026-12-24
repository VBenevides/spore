//! Man-page-style help for the `spore` terminal client.

pub const TEXT: &str = concat!(
    "\
NAME
    spore - terminal coding agent with a sandboxed Rust harness

SYNOPSIS
    spore [CLIENT OPTIONS] [SERVER OPTIONS]
    spore --plain [SERVER OPTIONS] < PROMPT
    spore --ssh HOST --remote-server PATH [--plain] [SERVER OPTIONS]

DESCRIPTION
    Spore is a terminal coding agent. The spore client is a full-screen TUI
    that starts spore-server as a child process and talks to it over the
    versioned JSON-RPC protocol on standard input and output. The TUI does not
    load provider credentials, run tools, or write session journals. The
    server owns policy, execution, credentials, sessions, jobs, and state.

    A fresh state selects no provider and no model. Run /login to connect an
    account, then /model to select the primary provider/model route. The
    primary selection is persisted in ~/.spore/config.yml. In the model
    picker, Ctrl+F saves a secondary route under the compatibility key
    \"fallback\"; Ctrl+Shift+F clears it. Subscription and API-key billing
    routes stay separate.

QUICK START
    1. Run \"make install\" to build and install the release binaries.
    2. Ensure ~/.local/bin is on PATH, then run \"spore\".
    3. Enter /login and choose Subscription or API Keys.
    4. Enter /model and select the primary provider/model.
    5. Type a prompt and press Enter.

CLIENT OPTIONS
    --server PATH
        Use PATH as the local spore-server executable. The default is the
        spore-server file beside the client executable.

    --plain
        Read one prompt from standard input, print the final text once, and
        exit without terminal initialization. Non-terminal standard input
        also selects this mode.

    --ssh HOST
        Run the server on HOST over SSH. Requires --remote-server and cannot
        be combined with --server.

    --remote-server PATH
        Absolute path of spore-server on the remote host. Used only with
        --ssh. Forwarded server paths refer to the remote host.

    -V, --version
        Print the Spore version to standard output and exit successfully.

    -h, --help
        Print this help text to standard output and exit successfully.

    All other arguments are forwarded to spore-server. Interactive launches
    add --auto-resume unless --resume, --auto-resume, --no-auto-resume,
    --plain, or an authentication command is present.

SERVER OPTIONS
    --workspace DIR
        Select the project root. It is mounted writable as /workspace in an
        isolated backend. The default is the current directory.

    --config FILE
        Load a trusted YAML or JSON configuration file. Explicit command-line
        flags override it. Repository configuration is not discovered.

    --state-dir DIR
        Select the private state directory. The default is ~/.spore, subject
        to SPORE_STATE_DIR and legacy XDG discovery. The directory must be
        owner-only and outside the workspace and every read-only root.

    --shell-env KEY=VALUE
        Add one explicit, allowlisted shell variable. May be repeated, up to
        64 entries; repeating a key on the command line is rejected. Values
        may contain '='. Only allowlisted build and toolchain keys are
        accepted. Credential-like keys such as API_KEY, TOKEN, SECRET, and
        PASSWORD are rejected. Host commands inherit the launching shell's
        environment with a fixed list of provider-key names and Spore variables
        filtered out. Other tokens may be inherited. Explicit entries override
        inherited values. Use --clean-env to disable inheritance.
        Sandbox backends keep their own private environment.

    --shell-home PATH
        Select the stable absolute HOME and TMPDIR for shell commands under
        backend none. By default, host commands preserve the launching shell's
        HOME and TMPDIR. With --clean-env, the default is <state_dir>/shell.
        The path must be absolute and at most 4096 bytes. An existing directory
        is preserved. Sandbox backends ignore it and keep a private home.

    --clean-env
        Disable host shell environment inheritance. Shell commands receive
        explicit --shell-env entries and the required baseline variables.

    --sandbox-ssh-agent|--no-sandbox-ssh-agent
        Enable or disable forwarding the SSH agent socket into supported
        sandboxes. This does not copy private keys.

    --read-only DIR
        Add a read-only reference root. May be repeated, up to 32 roots.

    --read-only-host
        Run read-only host inspection. Forwarded to the server, which uses
        backend none, locks ASK with no ACT, advertises only read and inspect,
        and disables edits, shell, jobs, and delegation. The footer shows
        READ-ONLY.

    --agent-backend spore-regular|spore-slim
        Select agent components independently of the execution backend.
        Default: spore-regular. spore-slim is a Spore backend derived from
        Pi 1.10.0. It runs in Rust and identifies as Spore. No Node or SDK is
        required. Both use the same compaction thresholds.

    --system-prompt-source spore-regular|spore-slim
    --instructions-source spore-regular|spore-slim
    --tools-source spore-regular|spore-slim
    --tool-schemas-source spore-regular|spore-slim
    --tool-output-source spore-regular|spore-slim
    --agent-loop-source spore-regular|spore-slim
    --context-source spore-regular|spore-slim
    --transport-source spore-regular|spore-slim
        Override individual components, independent of argument order.
        Schemas/output inherit --tools-source unless explicitly overridden.
        Presets and selectors accept legacy aliases: pi-rewrite/pi-native
        select spore-slim; spore-native selects spore-regular.
        Provider, model, reasoning, approvals, and sandbox stay unchanged.
        See docs/native-backends.md.

    --pi-sdk PATH
        Deprecated compatibility option. Accepted but ignored.

    --backend bubblewrap|none|docker|podman
        Select the execution backend. Bubblewrap is the default. none runs
        with host-user privileges and no filesystem isolation. docker and
        podman are optional Linux container backends.

    --container-image LOCAL_IMAGE
        Select the already-provisioned local image required by the docker and
        podman backends. Spore never pulls an image.

    --sandbox-scan-limit N
        Bound the startup secret-path scan to N entries, from 1 through
        1000000. The default is 1000000.

    --provider ROUTE
        Select a provider route: openai, openai-compatible, anthropic,
        codex, claude, commandcode, commandcode-sub, opencode, or
        opencode-go. A fresh state has no provider. With --model, this
        selects the default route; without an explicit model, the
        provider's built-in default model is used.

    --model ID
        Select the model identity. An explicit --model wins the default role.

    --thinking-level none|minimal|low|medium|high|xhigh|max
        Set an explicit reasoning effort on a model that advertises it.
        Supported levels come from provider metadata; unsupported levels
        are rejected with the supported list; no silent clamping. Omit
        it to leave the preference unset; none is explicit off, not an
        absent preference.

    --reasoning-trace|--no-reasoning-trace
        Enable or disable streaming and journaling provider-exposed reasoning.
        The default is on. This does not change --thinking-level.

    --profile default|minimal|review|benchmark|yolo
        Apply a permission preset. default preserves resolved settings;
        minimal is ASK with read and search only; review is ACT with
        read/write/edit/bash/search and one-call approvals; benchmark is ACT
        with read and search only, no delegation, and no network; yolo is ACT
        with approvals off and delegation on. A profile never changes the
        sandbox backend, and explicit flags win over it.

    --approval-policy off|lax|strict
        Set the approval policy for this session without changing the persisted
        file. off attaches no approval gate and turns guard decisions into
        allow. lax asks for dangerous writes. strict also asks for dangerous
        reads. Forced read-only host inspection always uses strict.
        Without this flag the persisted policy applies.

    --permission-mode strict|guarded|permissive|yolo
        Select the approval policy this launch uses. strict maps to strict,
        guarded maps to lax, and permissive and yolo map to off. The preset no
        longer changes ASK/ACT. Omit it to keep the persisted policy. A profile
        never changes this value. See docs/permissions.md.

    --tools-profile default|minimal
        Force the settings-UI Default tool set (read, search, write, edit, bash,
        jobs, service, discover_tools, web_search, ask_user_question, resources)
        or the Minimal set (read, search, write, edit, bash, jobs, service).
        The selection beats --profile.

    --act|--ask
        Select ACT or ASK tool mode. ACT is the default; --act is accepted
        for compatibility. ASK advertises read-only tools and denies mutation
        and shell calls.

    --adhd|--no-adhd
        Enable or disable ADHD-friendly presentation rules in the system
        prompt. The default is off.

    --delegate|--no-delegate
        Enable or disable delegated child agents. Delegation is off by
        default. Children use the selected backend. With --backend none,
        children run with host-user privileges and no OS isolation.

    --max-subagents N
        Limit concurrent child agents, from 1 through 8. The default is 2.
        This limit excludes the main agent.

    --resume SESSION
        Resume SESSION instead of starting an empty session.

    --auto-resume|--no-auto-resume
        Enable or disable automatic resume of the newest session in the
        current workspace that has at least one message. The server default
        is off; the interactive TUI enables it unless the launch is explicit.

    --role ROLE=PROVIDER/MODEL
        Assign a provider/model route to a model role. May be repeated.
        ROLE is default, smol, slow, plan, commit, vision, task, or advisor.

    --prewalk off|auto|on
        Select prewalk behavior. The default is off. When enabled, the target
        role must be configured.

    --prewalk-into ROLE
        Select the role used by prewalk. The default is smol.

    --advisor|--no-advisor
        Enable or disable the optional passive advisor. The default is off.
        An advisor has no tool authority.

    --advisor-role ROLE
        Select the advisor role. The role must be configured when the advisor
        is enabled.

    --script FILE
        Run an explicit offline provider fixture. Intended for tests and
        demonstrations; it never reads API keys.

SLASH COMMANDS
    Session
        /new              Start an empty session in the current workspace.
        /resume           Resume a recent session, or take SESSION directly.
        /session          Show the current session, workspace, and usage.
        /branch [NAME]    Fork at the current page and switch to the branch.
        /rewind [PAGE]    Fork at an earlier page and switch to the branch.
        /tree             Browse session pages and related branches.
        /compact          Summarize older interactions now.

    Model and authentication
        /model            Select the primary route; Ctrl+F saves the secondary
                          route and Ctrl+Shift+F clears it. The picker can add
                          saved provider/model pairs.
        /login [PROVIDER]  Log in to a subscription or API-key route.
        /accounts         Manage stored provider accounts and the active one.
        /usage            Show quota, reset, and status for signed-in accounts.

    Workflow
        /settings         Open the settings window over the conversation.
        /storage [clean]  Open Settings > General > Storage, or delete idle
                          sessions and prune archived tool output now.
        /mode [ask|act]   Show or set the live ASK/ACT tool mode.
        /delegate [on|off|status]
                          Toggle delegated sub-agents for this session.
        /adhd [on|off|status]
                          Toggle ADHD-friendly presentation rules.
        /send-queue       Queue one message. Add always to make Enter queue.
                          Queued messages show above the composer;
                          Alt+Up recalls the newest for editing. After the first
                          word, write //send-queue to tag one message.
        /send-steer       Steer one message (the default send mode).
                          Add always to restore Enter steering.
                          After the first word, write //send-steer.
        /jobs, /services, /agents
                          Open the job, service, and agent panels.

    Context and files
        /attach [PATH]    Attach an image to the next prompt; no path clears
                          pending attachments.
        /fs [PATH]        Insert a quoted workspace path into the composer.
        /clear            Clear the composer without sending a prompt.

    Detached work
        /btw QUESTION     Ask a detached side question without adding it to
                          later model context. Accepted during a turn, then
                          answered when that turn ends; QUESTION may also
                          close the message.
        /request TEXT     Save a detached FEAT/BUG request document without
                          adding it to conversation history.

    Help
        /help             Show the full command table.
        /hotkeys          Show the active keyboard shortcuts.

    /btw and /request must be the first non-whitespace token of the message.
    Everything after the command name is consumed literally as the question
    or request text, including other slash tokens and newlines. A closing
    /btw token instead sends the whole message before it as the side
    question, so a message ending in /btw asks the text before that token.
    /btw is answered during a turn: it runs on its own detached agent, with
    its own session seeded with the context you asked from, so it never waits
    for the turn to end and never moves the page you are reading.
    /request
    writes one owner-only Markdown file to
    <state_dir>/requests/YYYY-MM-DD-HHh-MMm_[FEAT|BUG]_NAME.md, detects FEAT
    or BUG from the wording, and starts the document with a visible Spore
    version header. A request never enters conversation history or later
    model context.

PROMPT SYNTAX
    /skill:NAME
        Load a configured or native skill. A token may appear anywhere in a
        prompt; the host loads every named skill and keeps the token in the
        message. Unknown names stay literal. Up to 8 skills and 64 KiB of
        skill text are accepted per turn.

    //
        Literal escape. A submitted //text that names no command is sent to the
        model with one slash removed, so //hello sends /hello as literal prompt
        text. An extra slash before a known command name runs that command:
        //clear clears the composer. Command completion on // inserts a
        doubled command token.

KEYS
    Enter
        Send the prompt. While a turn is active, hold the text in the queue and
        send it as a new prompt when the turn finishes.

    Alt+Enter
        Steer the active turn immediately. Send normally when idle.

    Shift+Enter, Ctrl+J
        Insert a newline in the composer.

    Ctrl+A
        Select all composer text. Home moves to the line start.

    Ctrl+Shift+C, Ctrl+Shift+V
        Copy selected text, or paste from the clipboard. Ctrl+V also pastes.
        These copy keys never cancel a turn or exit.

    Ctrl+C
        Cancel the active turn, or clear a non-empty idle composer. Three
        consecutive presses within 1.5 seconds on an idle empty composer quit.

    Ctrl+D
        Exit when the composer is empty. Otherwise delete the character to the
        right.

    Ctrl+O, Ctrl+X
        Open or copy the authorization URL while a browser login is shown.
        Ctrl+O otherwise toggles the focused transcript block.

    Ctrl+F, Ctrl+Shift+F
        In the model picker, save the highlighted model as the secondary route
        or clear that route.

    Page Up, Page Down
        Scroll the transcript by ten rows.

    Ctrl+Alt+Up, Ctrl+Alt+Down
        Focus the output pane, or return to the composer. A click on the output
        also focuses it. The focused pane has the accent border.

    Vim composer (Settings > General > Interface > Composer mode)
        Choose vim for Normal, Insert, and Visual editing. Use i to edit and
        v to select. Counts, d/c/y motions, f/t/F/T, undo, and dot repeat work.
        In Normal mode, r followed by a character replaces under the cursor;
        3rX replaces three characters with X. Esc cancels a pending replacement.
        Esc leaves Insert or Visual without counting toward interruption.
        Entering Insert or Visual resets the interruption counter.
        Enter still sends. Shift+Enter inserts a newline.

    Esc
        Close a menu, picker, panel, or editor. While a turn is active, the
        first Esc arms cancellation and a second Esc within 2 seconds cancels.
        On an idle composer, Esc clears the text but never exits.

",
    include_str!("../../../docs/state-layout.txt"),
    "
ENVIRONMENT
    SPORE_STATE_DIR
        Override the state directory. An explicit --state-dir still wins.

    XDG_DATA_HOME, HOME
        Used only to find an existing legacy state directory. New state
        defaults to ~/.spore.

    OPENAI_API_KEY, ANTHROPIC_API_KEY, OPENCODE_API_KEY,
    OPENCODE_GO_API_KEY
        Provider API keys. Launch environment keys take precedence over
        stored keys.

    SPORE_OPENCODE_CONSOLE_URL
        Override the OpenCode Console origin for OpenCode Go device login.
        HTTPS is required except for explicit loopback fixtures.

    SPORE_THEME, SPORE_LIGHT, SPORE_ASCII, SPORE_NO_IMAGES, NO_COLOR
        Interface theme and accessibility controls. NO_COLOR takes precedence
        over interface colors. TERM=dumb also selects portable markers.

    SPORE_KEY_TRACE
        Append every received key code, modifier set, and event kind to the
        named file. Use it to find out whether a terminal delivers a chord.

EXAMPLES
    spore
        Start the TUI in the current workspace.

    spore --workspace ~/src/project --max-subagents 4
        Work on one project with up to four concurrent child agents.

    spore --backend none --no-delegate --workspace /tmp/scratch
        Use explicit unsandboxed host execution with delegation disabled.

    spore --read-only ~/src/reference --ask
        Give the agent a read-only reference root and require ASK mode.

    printf 'Review this change.\\n' | spore --plain --provider codex
        Run one noninteractive turn using the Codex route.

    spore --ssh dev@example --remote-server /home/dev/.spore/bin/spore-server \\
        --workspace /srv/project
        Run the client locally against a server on an SSH host.

EXIT STATUS
    0
        Normal exit or successful --help.

    1
        Invalid arguments, startup or transport failure, a failed plain-mode
        turn, or another reported error. An interrupted interactive turn can
        still exit normally after the turn reports cancellation.

SEE ALSO
    docs/permissions.md, docs/tui.md, docs/server.md, docs/authentication.md,
    docs/execution.md, docs/shell-environment.md, docs/model-fallback.md,
    README.md

NOTES
    ACT is the default policy. Enabled write, edit, and shell tools run
    without approval dialogs unless one-call approvals are configured; --ask
    restricts mutation and shell execution.

    Delegation is off by default. When enabled, children use the selected backend.
    --backend none runs children with host-user privileges, without filesystem
    or network isolation. Private workspace copies are not a security sandbox.

    A fresh state has no model. A prompt sent before selection fails with:
    \"No model is selected. Connect a provider with /login, then select a
    model with /model.\"

    API-key and subscription billing stay separate. A subscription failure
    never switches automatically to API-key billing.

    /btw stores a detached display page but never enters later model context,
    checkpoints, compaction, or branch targets.

    /request writes only an owner-only file and a usage record. It never
    enters conversation history, pages, checkpoints, compaction, or later
    model context.
"
);

#[cfg(test)]
mod tests {
    use super::TEXT;

    #[test]
    fn files_section_matches_the_shared_state_layout() {
        assert!(TEXT.contains(include_str!("../../../docs/state-layout.txt")));
        assert!(TEXT.contains("~/.spore/settings.json"));
    }
}
