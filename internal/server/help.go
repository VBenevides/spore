package server

// HelpText is the man-page-style help shared with the Rust server.
const HelpText = `NAME
    spore-server - headless Spore JSON-RPC server and maintenance CLI

SYNOPSIS
    spore-server [SERVER OPTIONS]
    spore-server login PROVIDER [--method oauth] [SERVER OPTIONS]
    spore-server logout PROVIDER [SERVER OPTIONS]
    spore-server key PROVIDER [SERVER OPTIONS]
    spore-server accounts PROVIDER [--select ID|--remove ID] [SERVER OPTIONS]
    spore-server models PROVIDER [--refresh] [SERVER OPTIONS]
    spore-server catalog [--refresh] [SERVER OPTIONS]
    spore-server prompt show|set FILE|reset [SERVER OPTIONS]
    spore-server inspect SESSION [SERVER OPTIONS]
    spore-server reconcile SESSION --prompt-id N --tool-call ID
        --decision completed|not-run --evidence FILE [SERVER OPTIONS]
    spore-server goal start|status|complete|pause|resume|stop [TEXT]
        --session SESSION [--tokens N] [--retries N] [SERVER OPTIONS]
    spore-server branch SESSION --expected-records N [--page N] [--name LABEL]
        [SERVER OPTIONS]

DESCRIPTION
    Spore is a terminal coding agent. spore-server is the headless process. In
    server mode it reads JSON-RPC frames from standard input and writes only
    protocol frames to standard output. It owns policy, execution, provider
    credentials, sessions, jobs, delegation, and state; the TUI is a separate
    client.

    The same executable provides bounded maintenance commands for login,
    account management, prompt review, recovery, goals, and branching. A fresh
    state selects no provider and no model. Use /login and /model in the TUI,
    or --provider and --model on a trusted launch.

    A profile changes permission, tools, approvals, delegation, and network
    posture. A profile never changes the sandbox backend;
    explicit flags win over it.

COMMANDS
    login PROVIDER [--method oauth]
        Log in to a provider route. Manual browser completion is the norm.
        login opencode-go uses device-code OAuth by default; --method oauth
        selects that path explicitly. Other providers reject --method.

    logout PROVIDER
        Remove the selected stored credential for PROVIDER.

    key PROVIDER
        Read one API key from standard input and store it. Use key opencode-go
        for the OpenCode Go API-key path. Subscription providers use login
        instead. Keys are never accepted as command arguments.

    accounts PROVIDER [--select ID|--remove ID]
        List stored accounts as JSON, select one active account, or remove one
        account and its secret material.

    models PROVIDER [--refresh]
        List the provider model catalog as JSON, optionally refreshing the
        private bounded discovery cache.

    catalog [--refresh]
        Print the models that the public catalog added after this release, as
        JSON. --refresh asks the public catalogs now for each route that has an
        account or key. SPORE_MODEL_CATALOG_REFRESH=off stops the automatic
        check, and SPORE_MODEL_CATALOG_URL replaces the catalog address.

    prompt show|set FILE|reset
        show prints the redacted effective static system prompt. set reads one
        UTF-8 regular file of up to 16 KiB; reset removes the customization
        and is idempotent. The fixed base cannot be removed, and delegated
        children inherit the customization. prompt set is UTF-8 up to 16 KiB.

    inspect SESSION
        Print a bounded JSON report of prompt and tool identities and saved
        intent/outcome flags. Inspection does not print tool arguments or
        output.

    reconcile SESSION --prompt-id N --tool-call ID
        --decision completed|not-run --evidence FILE
        Record one reviewed decision for an uncertain tool call. Evidence must
        be a reviewed UTF-8 text file. Recovery never runs a provider or
        replays tools.

    goal start|status|complete|pause|resume|stop [TEXT] --session SESSION
        Manage the durable goal record for one session. start takes an
        objective, complete takes one durable output, and stop takes an optional
        reason. Budgets use --tokens and --retries; goals have no turn or time
        limit. One goal is open per session, and success needs a durable output.

    branch SESSION --expected-records N [--page N] [--name LABEL]
        Copy the complete session or one completed page prefix into a new
        session. Branch requires a stopped source server and a complete record
        boundary; --expected-records must match the total source record count.
        --page forks only the prefix through that completed page, and --name
        labels a page branch. Copied tools are never replayed.

OPTIONS
    General
        --config FILE
            Load a trusted YAML or JSON configuration of at most 64 KiB.
            Explicit command-line values override it.

        --workspace DIR
            Select the project root. The default is the current directory.

        --state-dir DIR
            Select the private state directory. It must be owner-only and
            outside the workspace and every read-only root. This is the final
            override after SPORE_STATE_DIR and legacy XDG discovery.

        --shell-env KEY=VALUE
            Add one explicit, allowlisted shell variable. May be repeated, up
            to 64 entries; repeating a key on the command line is rejected.
            Values may contain '=' and are at most 4096 bytes. Only
            allowlisted build and toolchain keys are accepted; credential-like
            keys such as API_KEY, TOKEN, SECRET, and PASSWORD are always
            rejected. Host commands inherit the launching shell's environment
            with a fixed list of provider-key names and Spore variables filtered
            out. Other tokens may be inherited. Explicit entries override inherited
            values. Use --clean-env to disable inheritance.
            Sandbox backends keep their own private environment.

        --shell-home PATH
            Select the stable absolute HOME and TMPDIR for shell commands
            under backend none. By default, host commands preserve the launching
            shell's HOME and TMPDIR. With --clean-env, the default is state_dir/shell.
            The path must be absolute and at most 4096 bytes. Missing directories
            are created owner-only. Sandbox backends keep a private home.

        --clean-env
            Disable host shell environment inheritance. Shell commands receive
            explicit --shell-env entries and the required baseline variables.

        --sandbox-ssh-agent|--no-sandbox-ssh-agent
            Enable or disable forwarding the SSH agent socket into supported
            sandboxes. This does not copy private keys.

        --read-only DIR
            Add a read-only reference root. May be repeated, up to 32 roots.

        --read-only-host
            Force host-inspection mode: backend none, locked PLAN with no EXEC,
            read and inspect tools only, and no edits, shell, jobs, or
            delegation. Credential and model writes are rejected, the proxy
            listener cannot be started, and the guard protects state and
            credential paths. Settings stay editable.

        --agent-backend spore-regular|spore-slim
            Select the agent-component preset independently of --backend.
            The default is spore-regular. spore-slim is a Spore backend derived
            from Pi 1.10.0. It runs in Rust with guarded tools and inline
            compaction. No Node or SDK is required. The agent identifies as Spore.
            Legacy aliases: pi-rewrite/pi-native select spore-slim;
            spore-native selects spore-regular. Compaction thresholds are shared.

        --pi-sdk ABSOLUTE_PACKAGE_DIRECTORY
            Deprecated compatibility option. The Rust backend ignores it.
            No package is loaded or executed.

        --system-prompt-source spore-regular|spore-slim
        --instructions-source spore-regular|spore-slim
        --tools-source spore-regular|spore-slim
        --tool-schemas-source spore-regular|spore-slim
        --tool-output-source spore-regular|spore-slim
        --agent-loop-source spore-regular|spore-slim
        --context-source spore-regular|spore-slim
        --transport-source spore-regular|spore-slim
            Override individual components. Order does not affect inheritance.
            Schemas/output inherit --tools-source unless explicitly overridden.
            Every selector accepts the legacy aliases listed under --agent-backend.
            Slim tools are read, bash, edit, and write. Regular retains its extended
            tools with slim schema or output overrides. Both presets support all
            registered providers, including API-key and subscription routes.
            Credentials, model, reasoning, approvals, and sandbox stay unchanged.

        --backend bubblewrap|none|docker|podman
            Select the execution backend. Bubblewrap is the default. none is
            explicit unsandboxed host execution. docker and podman require
            --container-image.

        --container-image LOCAL_IMAGE
            Select the already-provisioned local image used by docker or
            podman. Spore never pulls an image.

        --sandbox-scan-limit N
            Bound the startup secret-path scan to 1 through 1000000 entries.
            The default is 1000000.

        --resume SESSION
            Resume SESSION instead of starting an empty session.

        --auto-resume|--no-auto-resume
            Enable or disable automatic resume. The server default is off. The
            interactive TUI enables it unless the launch is explicit or
            plain, or the saved Settings value is off.

        --script FILE
            Run an explicit offline provider fixture. Intended for tests and
            demonstrations; it never reads API keys.

        -V, --version
            Print the server version to standard output and exit successfully.

        -h, --help
            Print this help text to standard error and exit successfully.

    Models and policy
        --provider ROUTE
            Select a provider route: openai, openai-compatible, anthropic,
            codex, claude, commandcode, commandcode-sub, opencode, or
            opencode-go. A fresh state has no provider. With --model, this
            selects the default route; without an explicit model, the
            provider's built-in default model is used.

        --model ID
            Select a model identity of 1 through 256 characters. Explicit
            --model wins the default role. A bare --model without --provider
            does not select a provider.

        --thinking-level none|minimal|low|medium|high|xhigh|max
            Set an explicit reasoning effort on a model that advertises it.
            Supported levels come from provider metadata; unsupported levels
            are rejected with the supported list; no silent clamping. Omit
            it to leave the preference unset; none is explicit off, not an
            absent preference.

        --reasoning-trace / --no-reasoning-trace
            Stream and journal provider-exposed reasoning (default: on).

        --role ROLE=PROVIDER/MODEL
            Assign a provider/model route to a model role. May be repeated;
            the last assignment for a role wins. ROLE is general, default, smol,
            slow, plan, commit, vision, task, or advisor.

        --prewalk off|auto|on
            Select prewalk behavior. The default is off. When enabled,
            --prewalk-into must name a configured role or default.

        --prewalk-into ROLE
            Select the target role for prewalk. The default is smol.

        --advisor|--no-advisor
            Enable or disable the optional passive advisor. The default is
            off. The advisor is bounded, has no tool authority, and does not
            affect the main turn if its review fails.

        --advisor-role ROLE
            Select the advisor role. It must be configured when the advisor is
            enabled.

        --profile default|minimal|review|benchmark|yolo
            Apply a permission preset. See PROFILES.

        --approval-policy off|lax|strict
            Set the approval policy for this session without changing the
            persisted file. off attaches no approval gate and turns guard
            decisions into allow. lax keeps the gate for dangerous writes.
            strict also asks for dangerous reads. Forced read-only host
            inspection always uses strict. Without this flag the persisted
            policy applies. See docs/permissions.md.

        --permission-mode strict|guarded|permissive|yolo
            Select the approval policy this launch uses. strict maps to
            strict, guarded maps to lax, and permissive and yolo map to off.
            The preset no longer changes PLAN/EXEC. Omit it to keep the
            persisted policy. A profile never changes this value.

        --tools-profile default|minimal
            Force the settings-UI Default tool set (read, search, write, edit, bash,
            jobs, service, discover_resources, web_search, ask_user_question)
            or the Minimal set (read, search, write, edit, bash, jobs, service).
            The explicit selection beats --profile.

        --exec|--plan
            Select EXEC or PLAN tool mode. EXEC is the default. PLAN advertises
            read-only tools, plus write and edit under .agent-work/. It denies
            other mutation and shell execution.

        --adhd|--no-adhd
            Enable or disable ADHD-friendly presentation rules in the system
            prompt. The default is off.

        --delegate|--no-delegate
            Enable or disable delegated child agents. Delegation is off by
            default. Children use the selected backend. With --backend none,
            children run with host-user privileges and no OS isolation.

        --max-subagents N
            Limit concurrent child agents, from 1 through 8. The default is 2
            and excludes the main agent.

PROFILES
    default
        Preserve the resolved mode, tools, approvals, delegation, and network
        settings.

    minimal
        PLAN mode with read and search only. Delegation and network are off.

    review
        EXEC mode with read, write, edit, bash, and search. One-call approvals
        are required for mutations. Delegation and network are off.

    benchmark
        Reproducible benchmark posture: EXEC mode with read and search only.
        Delegation and network are off.

    yolo
        Unattended EXEC mode with approvals off and delegation on. Intended
        only for disposable workspaces.

    A profile never changes the sandbox backend;
    explicit flags win over it. Profiles do not select or rewrite model
    roles.

ROLES
    Repeat --role for general, default, smol, slow, plan, commit, vision,
    task, or advisor. Values are PROVIDER/MODEL, with the provider routes that
    --provider accepts.

    Credentials and billing routes stay separate. A role uses its own
    provider's environment key or stored account pool and never borrows
    another route's credential. Explicit --model wins the default role.

    prewalk defaults to off and requires a configured role when enabled. An
    advisor is passive, bounded, and has no tool authority.

AUTO-RESUME
    Without --resume, --script, a maintenance command, or --no-auto-resume,
    --auto-resume resumes the newest session in the current workspace that has
    at least one message. The initial state reports auto_resumed: true.

    Candidates come from state_dir/sessions/ first and legacy root journals
    second. Empty sessions, other workspaces, symlinks, non-private files,
    invalid headers, and sessions with uncertain effects are skipped. There is
    no cross-workspace auto-resume.

PROVIDERS
    Routes are openai, openai-compatible, anthropic, codex, claude,
    commandcode, commandcode-sub, opencode, and opencode-go. login uses
    manual browser completion, except login opencode-go which uses
    device-code OAuth by default (--method oauth). Use key commandcode for
    a Command Code API key, or key opencode-go for an API key. Key input
    is read from standard input.

    API-key environment variables are OPENAI_API_KEY, ANTHROPIC_API_KEY,
    OPENAI_COMPATIBLE_API_KEY, OPENCODE_API_KEY, OPENCODE_GO_API_KEY,
    COMMAND_CODE_API_KEY, and COMMAND_CODE_SUB_API_KEY. Launch environment
    keys take precedence over stored keys. Subscription requests never
    switch automatically to API-key billing, and API and subscription
    credits remain separate.

FILES
    ~/.spore/config.yml
        Seeded general configuration. A fresh file has no provider or model.

    ~/.spore/settings.json
        Private interface-only saved defaults. General saved settings live in
        config.yml.

    ~/.spore/sessions/
        Durable session journals and per-session images. Legacy journals
        directly below the state directory remain readable.

    ~/.spore/shell/
        Default stable HOME and TMPDIR for shell commands under backend none.
        It is created owner-only and is not used by sandbox backends.

    ~/.spore/auth/auth.json
        Owner-only account and credential store. The auth/ directory is 0700
        and the file is 0600.

    ~/.spore/agent/
        Optional SYSTEM.md, APPEND_SYSTEM.md, and AGENT.md prompt overrides.
        Each must be an owner-only regular UTF-8 file of at most 16 KiB.

    ~/.spore/skills/
        Global native skills, discovered one level deep from SKILL.md or
        <child>/SKILL.md.

    ~/.spore/requests/
        Generated /request documents, one owner-only Markdown file per call.

    ~/.spore/system_prompt.md
        Legacy supplemental system-prompt customization managed by prompt
        set and prompt reset.

ENVIRONMENT
    SPORE_STATE_DIR
        Override the state directory. --state-dir and an explicit --config
        state_dir remain more specific.

    XDG_DATA_HOME, HOME
        Used only to find an existing legacy state directory. New state
        defaults to ~/.spore.

    OPENAI_API_KEY, ANTHROPIC_API_KEY, OPENCODE_API_KEY,
    OPENCODE_GO_API_KEY, COMMAND_CODE_API_KEY
        Provider API keys. Explicit host input wins over the environment, and
        the environment wins over a stored key.

    SPORE_OPENCODE_CONSOLE_URL
        Override the OpenCode Console origin for OpenCode Go device login.
        HTTPS is required except for explicit loopback fixtures.

EXAMPLES
    spore-server --provider codex --workspace /path/to/project
        Start server mode with the Codex route on one project.

    spore-server --profile review --workspace /path/to/project
        Start with EXEC, review tools, and one-call mutation approvals.

    spore-server login opencode-go
        Start the OpenCode Go device-code login.

    spore-server key opencode-go
        Read and store an OpenCode Go API key from standard input.

    spore-server prompt show --state-dir ~/.spore
        Print the redacted effective static system prompt.

    spore-server inspect SESSION --state-dir ~/.spore
        Inspect a stopped session for uncertain tool effects.

    spore-server branch SESSION --state-dir ~/.spore --expected-records 42
        Copy a complete stopped session into a new branch.

EXIT STATUS
    0
        Normal completion or successful --help.

    1
        Invalid arguments or configuration, authentication failure, startup or
        transport failure, recovery or branch rejection, or another reported
        error. Diagnostics are written to standard error.

SEE ALSO
    docs/permissions.md, docs/server.md, docs/authentication.md,
    docs/execution.md, docs/model-fallback.md, docs/prompt.md,
    docs/recovery.md, docs/goals.md, docs/branching.md, README.md

NOTES
    Stdout is reserved for JSON-RPC in server mode. Maintenance commands use
    stdout for their JSON or text result and stderr for diagnostics. Start
    server mode with the version-1 initialize request.

    Recovery never runs a provider or replays tools. Stop the session server
    before inspect, reconcile, or branch, and confirm the complete record
    boundary before branching. Do not guess when an effect is uncertain.

    One goal is open per session. A goal cannot complete without a durable
    output, and the goal controller does not schedule turns itself.

    prompt set is UTF-8 up to 16 KiB. The fixed base cannot be removed.
    Delegated children inherit the customization that exists when they start.

    Branch requires a stopped source server and complete record boundary.
    Copied tools are never replayed, and a branch is conversation history, not
    a workspace snapshot.

    A fresh state has no model. Set --provider and --model, or use /login and
    /model in the TUI. Subscription and API-key billing stay separate.
`

var helpText = HelpText
