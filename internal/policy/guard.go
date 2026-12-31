package policy

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"strings"
	"sync/atomic"
)

// ApprovalMode is the approval policy. Any other value means lax.
type ApprovalMode string

const (
	ApprovalOff    ApprovalMode = "off"
	ApprovalLax    ApprovalMode = "lax"
	ApprovalStrict ApprovalMode = "strict"
)

// ParseApprovalMode accepts "off", "lax" and "strict".
func ParseApprovalMode(value string) (ApprovalMode, bool) {
	switch mode := ApprovalMode(value); mode {
	case ApprovalOff, ApprovalLax, ApprovalStrict:
		return mode, true
	}
	return ApprovalLax, false
}

// GuardAction is the configured answer for one class of access.
type GuardAction string

const (
	GuardAllow GuardAction = "allow"
	GuardAsk   GuardAction = "ask"
	GuardDeny  GuardAction = "deny"
)

// UnmarshalText rejects unknown actions.
func (a *GuardAction) UnmarshalText(text []byte) error {
	switch action := GuardAction(text); action {
	case GuardAllow, GuardAsk, GuardDeny:
		*a = action
		return nil
	}
	return fmt.Errorf("unknown guard action %q", text)
}

// Risk orders how dangerous an operation is.
type Risk int

const (
	RiskLow Risk = iota
	RiskMedium
	RiskHigh
)

// Ask is the content of an approval request.
type Ask struct {
	Risk        Risk
	Reasons     []string
	Operations  []string
	MatchedRule string // empty when no rule matched
}

// Decision is the guard answer. Reason is set for GuardDeny. Ask is set for
// GuardAsk.
type Decision struct {
	Action GuardAction
	Reason string
	Ask    *Ask
}

var allowed = Decision{Action: GuardAllow}

func denied(reason string) Decision { return Decision{Action: GuardDeny, Reason: reason} }

func asked(risk Risk, reason string) Decision {
	return Decision{Action: GuardAsk, Ask: &Ask{Risk: risk, Reasons: []string{reason}}}
}

const (
	maxRules      = 128
	maxPatternLen = 256

	unparsedSyntax  = "unparsed shell syntax"
	hardDenial      = "path is permanently denied"
	shellLimit      = "the guard reads command text, not behavior, so a program that builds the path at run time is not checked"
	rootScope       = "the read is outside the workspace and not under the home directory"
	rootScopeDenied = "reads outside the workspace and home are blocked while approvals are off"
)

var defaultBashAllow = []string{
	"pwd", "git status*", "git diff*", "git log*", "git show*", "git stash list*", "git stash show*",
	"git stash pop*", "git stash apply*", "git rev-parse*", "git branch --show-current", "ls*", "cat*",
	"head*", "tail*", "wc*", "rg*", "grep*", "sed -n*", "echo*", "printf*", "test*", "true", "false",
	"date*", "whoami", "uname*", "which*", "command -v*", "cargo test*", "cargo check*",
	"cargo build*", "cargo clippy*", "cargo fmt*", "pytest*", "python -m pytest*", "go test*",
}

var defaultBashDeny = []string{
	"rm -rf /", "rm -rf /*", "rm -rf ~", "rm -rf $HOME", "rm -rf .", "rm -rf ..", "rm -fr /",
	"sudo*", "su*", "doas*", "pkexec*", "chroot*", "setpriv*", "runuser*", "mkfs*", "fdisk*",
	"parted*", "dd *of=/dev/*", "shutdown*", "reboot*", "poweroff*", "halt*", "init 0", "init 6",
	"chmod 777 /*", "chown * /*", "*curl*|*sh*", "*curl*|*bash*", "*wget*|*sh*", "*wget*|*bash*",
	"git push --force*", "git push -f*", "find *-exec*", "find *-delete*", "find *-ok*",
}

var defaultProtectedPaths = []string{
	".git/**", ".env", ".env.*", "**/.env", "**/.env.*", "**/.ssh/**", "**/.aws/**", "**/*.pem",
	"**/id_rsa*", "**/.npmrc", "**/.cargo/credentials*", "**/.config/gcloud/**",
}

// GuardPolicy configures a Guard. An empty Home or DownloadDir means none.
type GuardPolicy struct {
	Workspace      string      `json:"workspace"`
	ReadOnlyRoots  []string    `json:"read_only_roots"`
	WritableRoots  []string    `json:"writable_roots"`
	DownloadDir    string      `json:"download_dir"`
	OutsideRead    GuardAction `json:"outside_read"`
	OutsideWrite   GuardAction `json:"outside_write"`
	OutsideShell   GuardAction `json:"outside_shell"`
	BashDefault    GuardAction `json:"bash_default"`
	BashAllow      []string    `json:"bash_allow"`
	BashDeny       []string    `json:"bash_deny"`
	ProtectedRead  GuardAction `json:"protected_read"`
	ProtectedWrite GuardAction `json:"protected_write"`
	ProtectedPaths []string    `json:"protected_paths"`
	DenyPaths      DenyPaths   `json:"deny_paths"`
	Home           string      `json:"home"`
}

// DefaultGuardPolicy is the policy for the current directory.
func DefaultGuardPolicy() GuardPolicy {
	workspace, err := os.Getwd()
	if err != nil {
		workspace = "."
	}
	return GuardPolicy{
		Workspace:      workspace,
		OutsideRead:    GuardAsk,
		OutsideWrite:   GuardDeny,
		OutsideShell:   GuardAsk,
		BashDefault:    GuardAsk,
		BashAllow:      slices.Clone(defaultBashAllow),
		BashDeny:       slices.Clone(defaultBashDeny),
		ProtectedRead:  GuardAsk,
		ProtectedWrite: GuardDeny,
		ProtectedPaths: slices.Clone(defaultProtectedPaths),
		DenyPaths:      DefaultDenyPaths(),
	}
}

// ParseGuardPolicy reads a policy. Absent members keep their defaults. Unknown
// members are errors. A null would silently clear a rule list, so only the two
// optional members accept it.
func ParseGuardPolicy(data []byte) (GuardPolicy, error) {
	decoder := jsontext.NewDecoder(bytes.NewReader(data))
	for {
		token, err := decoder.ReadToken()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return GuardPolicy{}, err
		}
		if token.Kind() == 'n' {
			if at := decoder.StackPointer(); at != "/home" && at != "/download_dir" {
				return GuardPolicy{}, fmt.Errorf("guard policy member %s is null", at)
			}
		}
	}
	policy := DefaultGuardPolicy()
	if err := json.Unmarshal(data, &policy, json.RejectUnknownMembers(true)); err != nil {
		return GuardPolicy{}, err
	}
	return policy, nil
}

type compiledRule struct {
	pattern            string
	matcher, directory *glob
}

func (r compiledRule) match(value string) bool {
	return r.matcher.match(value) || (r.directory != nil && r.directory.match(value))
}

func compileRules(label string, patterns []string, separator bool) ([]compiledRule, error) {
	if len(patterns) > maxRules {
		return nil, fmt.Errorf("%s has %d rules; the maximum is %d", label, len(patterns), maxRules)
	}
	rules := make([]compiledRule, 0, len(patterns))
	for i, pattern := range patterns {
		if len(pattern) > maxPatternLen {
			return nil, fmt.Errorf("%s[%d] is %d bytes; patterns are limited to %d", label, i, len(pattern), maxPatternLen)
		}
		rule := compiledRule{pattern: pattern}
		var err error
		if rule.matcher, err = compileGlob(pattern, separator); err != nil {
			return nil, fmt.Errorf("%s[%d] is invalid: %w", label, i, err)
		}
		if base, ok := strings.CutSuffix(pattern, "/**"); separator && ok && base != "" {
			if rule.directory, err = compileGlob(base, true); err != nil {
				return nil, fmt.Errorf("%s[%d] is invalid: %w", label, i, err)
			}
		}
		rules = append(rules, rule)
	}
	return rules, nil
}

// Guard decides what a command or file tool may do.
type Guard struct {
	policy          GuardPolicy
	home            string
	hard            *DenyMatcher
	deny, protected []compiledRule
	sandbox         []SandboxPath
	mode            atomic.Value // ApprovalMode
}

// NewGuard resolves the roots and compiles the rules of a policy.
func NewGuard(policy GuardPolicy) (*Guard, error) {
	workspace, _ := canonicalizeBest(absolutePath(policy.Workspace))
	policy.Workspace = workspace
	roots := make([]string, 0, len(policy.ReadOnlyRoots))
	for _, root := range policy.ReadOnlyRoots {
		resolved, _ := canonicalizeBest(absolutePath(joinPath(workspace, root)))
		roots = append(roots, resolved)
	}
	policy.ReadOnlyRoots = roots
	policy.WritableRoots = slices.Clone(policy.WritableRoots)
	if _, err := compileRules("bash_allow", policy.BashAllow, false); err != nil {
		return nil, err
	}
	g := &Guard{policy: policy}
	var err error
	if g.deny, err = compileRules("bash_deny", policy.BashDeny, false); err != nil {
		return nil, err
	}
	if g.protected, err = compileRules("protected_paths", policy.ProtectedPaths, true); err != nil {
		return nil, err
	}
	g.home = "/nonexistent-home"
	if home, ok := g.configuredHome(); ok {
		g.home, _ = canonicalizeBest(absolutePath(home))
	}
	if g.hard, err = policy.DenyPaths.Matcher(g.home); err != nil {
		return nil, err
	}
	g.mode.Store(ApprovalLax)
	return g, nil
}

func (g *Guard) configuredHome() (string, bool) {
	if g.policy.Home != "" {
		return g.policy.Home, true
	}
	return os.LookupEnv("HOME")
}

// ApprovalPolicy is the current mode.
func (g *Guard) ApprovalPolicy() ApprovalMode { return g.mode.Load().(ApprovalMode) }

// SetApprovalPolicy changes the mode. An unknown value selects lax.
func (g *Guard) SetApprovalPolicy(mode ApprovalMode) {
	mode, _ = ParseApprovalMode(string(mode))
	g.mode.Store(mode)
}

func (g *Guard) applyApprovalPolicy(mode ApprovalMode, decision Decision) Decision {
	if decision.Action == GuardDeny && strings.HasPrefix(decision.Reason, hardDenial) {
		return decision
	}
	if mode == ApprovalOff {
		if decision.Action == GuardAsk && slices.Contains(decision.Ask.Reasons, rootScope) {
			return denied(rootScopeDenied)
		}
		return allowed
	}
	if decision.Action == GuardDeny {
		return asked(RiskHigh, decision.Reason)
	}
	return decision
}

// CheckCommand judges a shell command with the current mode.
func (g *Guard) CheckCommand(command string) Decision {
	return g.checkCommand(g.ApprovalPolicy(), command)
}

// PreviewCommand returns the lax and strict answers.
func (g *Guard) PreviewCommand(command string) (lax, strict Decision) {
	return g.checkCommand(ApprovalLax, command), g.checkCommand(ApprovalStrict, command)
}

func (g *Guard) downloadFolderDecision(mode ApprovalMode, command string) (Decision, bool) {
	folder := g.policy.DownloadDir
	if folder == "" {
		return Decision{}, false
	}
	outcome, reason := classifyDownload(command, g.policy.Workspace, folder, g.hostSpelling)
	if outcome != downloadUpload && LoopbackDownload(command) && mode != ApprovalStrict {
		return allowed, true
	}
	askUnlessOff := func(denial, reason, rule string) Decision {
		if mode == ApprovalOff {
			return denied(denial)
		}
		return Decision{Action: GuardAsk, Ask: &Ask{
			Risk: RiskHigh, Reasons: []string{reason},
			Operations: []string{"shell " + command}, MatchedRule: rule,
		}}
	}
	switch outcome {
	case downloadAllowed:
		return allowed, true
	case downloadDenied:
		return denied("download blocked: " + reason), true
	case downloadUpload:
		return askUnlessOff("upload blocked while approvals are off: "+reason,
			"an upload sends data to a server: "+reason, "download_upload"), true
	case downloadAsk:
		return askUnlessOff("an interpreter over a downloaded file is blocked while approvals are off",
			"an interpreter runs a file from the download folder", "download_interpreter"), true
	}
	return Decision{}, false
}

func (g *Guard) downloadToolDecision(mode ApprovalMode, command string) (Decision, bool) {
	if !RequiresDownloadApproval(command) {
		return Decision{}, false
	}
	if LoopbackDownload(command) && mode != ApprovalStrict {
		return allowed, true
	}
	if mode == ApprovalOff {
		return denied("download tools are blocked while approvals are off"), true
	}
	var c collected
	if err := g.collect(command, 0, &c); err != nil {
		return g.applyApprovalPolicy(ApprovalStrict, denied(err.Error())), true
	}
	c.note(RiskHigh, "download tool requires approval", "")
	return c.finish(), true
}

func (g *Guard) checkCommand(mode ApprovalMode, command string) Decision {
	command = lossy(command)
	if decision, ok := g.downloadFolderDecision(mode, command); ok {
		return decision
	}
	if decision, ok := g.downloadToolDecision(mode, command); ok {
		return decision
	}
	if mode == ApprovalOff {
		if reason, ok := g.offDenial(command); ok {
			return denied(reason)
		}
		return allowed
	}
	if strings.TrimSpace(command) == "" {
		return g.applyApprovalPolicy(mode, asked(RiskMedium, "empty command"))
	}
	var c collected
	var decision Decision
	switch err := g.collect(command, 0, &c); {
	case err == nil:
		if len(c.commands) == 0 && len(c.reasons) == 0 {
			c.note(RiskMedium, "command has no analyzable command", "")
		}
		decision = c.finish()
	case strings.HasPrefix(err.Error(), hardDenial):
		decision = denied(err.Error() + "; " + shellLimit)
	default:
		decision = denied(err.Error())
	}
	return g.applyApprovalPolicy(mode, decision)
}

var fileToolAccess = map[string]Access{"read": Read, "search": Read, "ast_search": Read, "write": Write, "edit": Write}

// CheckFileTool judges the "path" argument of a file tool.
func (g *Guard) CheckFileTool(name string, arguments map[string]any) Decision {
	mode := g.ApprovalPolicy()
	access, ok := fileToolAccess[name]
	if !ok {
		return allowed
	}
	value, ok := arguments["path"]
	if !ok {
		return allowed
	}
	path, isText := value.(string)
	if !isText {
		return g.applyApprovalPolicy(mode, asked(RiskHigh, name+" path must be a string"))
	}
	if reason, ok := g.hardPathDenial(path, access); ok {
		return denied(reason)
	}
	if path == "" {
		return g.applyApprovalPolicy(mode, asked(RiskHigh, name+" path is empty"))
	}
	var c collected
	c.operate(access.verb() + " " + path)
	resolved, uncertain, err := g.resolvePathText(path)
	switch {
	case err != nil:
		c.note(RiskHigh, err.Error(), "")
	case uncertain:
		c.note(RiskHigh, "cannot fully resolve path "+quoteRust(path), "")
	default:
		if err := g.applyPathRules(resolved, access, false, &c); err != nil {
			return g.applyApprovalPolicy(mode, denied(err.Error()))
		}
	}
	return g.applyApprovalPolicy(mode, c.finish())
}

// CommandReadOnly reports a command that provably only reads.
func (g *Guard) CommandReadOnly(command string) bool {
	if strings.TrimSpace(command) == "" || strings.Contains(command, "$(") || strings.ContainsAny(command, "`\n") {
		return false
	}
	var c collected
	if g.collect(command, 0, &c) != nil || len(c.commands) == 0 {
		return false
	}
	for _, operation := range c.operations {
		if strings.HasPrefix(operation, "write ") || strings.HasPrefix(operation, "redirect write ") {
			return false
		}
	}
	for _, reason := range c.reasons {
		for _, mark := range []string{"opaque interpreter", "redirection", "xargs", "nesting limit", "is dynamic", "cannot fully resolve"} {
			if strings.Contains(reason, mark) {
				return false
			}
		}
	}
	for _, info := range c.commands {
		if !readOnlyShellCommand(info.tokens) {
			return false
		}
	}
	return true
}

func (g *Guard) offDenial(command string) (string, bool) {
	var c collected
	err := g.collect(command, 0, &c)
	switch {
	case err != nil && strings.HasPrefix(err.Error(), hardDenial):
		return err.Error() + "; " + shellLimit, true
	case err == nil && slices.Contains(c.reasons, rootScope):
		return rootScopeDenied, true
	}
	return g.hardDynamicDenial(&c)
}

// textDenial checks one word that can hold expansions.
func (g *Guard) textDenial(raw string, access Access) (string, bool) {
	home, hasHome := g.configuredHome()
	token := strings.Trim(stripDynamic(raw, home, hasHome), "\"';()`")
	if len(token) < 3 || (!strings.Contains(token, "/") && !strings.HasPrefix(token, "~")) || strings.Contains(token, "*") {
		return "", false
	}
	return g.hardPathDenial(token, access)
}

func (g *Guard) hardDynamicDenial(c *collected) (string, bool) {
	for _, operation := range c.operations {
		access := Read
		raw, ok := strings.CutPrefix(operation, "read ")
		if !ok {
			access = Write
			if raw, ok = strings.CutPrefix(operation, "write "); !ok {
				continue
			}
		}
		if strings.Contains(raw, "$(") {
			if reason, ok := g.hardTextDenial(raw, access); ok {
				return reason + "; " + shellLimit, true
			}
		}
		if reason, ok := g.textDenial(raw, access); ok {
			return reason + "; " + shellLimit, true
		}
	}
	return "", false
}

func (g *Guard) hardTextDenial(text string, access Access) (string, bool) {
	for _, raw := range strings.Fields(text) {
		if reason, ok := g.textDenial(raw, access); ok {
			return reason, true
		}
	}
	return "", false
}

func (g *Guard) hardPathDenial(raw string, access Access) (string, bool) {
	if strings.TrimSpace(raw) == "" {
		return "", false
	}
	resolved, uncertain, err := g.resolvePathText(raw)
	if err != nil {
		return "", false
	}
	candidates := []string{resolved}
	// A rule can also name the folder as the sandbox does.
	if strings.HasPrefix(raw, "/") && g.hostSpelling(raw) != raw {
		candidates = append(candidates, lexicalNormalize(raw))
	}
	if uncertain {
		candidates = append(candidates, danglingTargets(resolved)...)
	}
	for _, path := range candidates {
		if denial, ok := g.hard.Check(path, access); ok {
			return hardDenialReason(path, denial), true
		}
	}
	return "", false
}

func hardDenialReason(path string, denial Denial) string {
	return fmt.Sprintf("%s: %s matches %s rule %s", hardDenial, lossy(path), denial.List, quoteRust(denial.Rule))
}

func danglingTargets(start string) []string {
	var targets []string
	current := start
	for range 40 {
		target, err := os.Readlink(current)
		if err != nil {
			break
		}
		if !strings.HasPrefix(target, "/") {
			parent, ok := parentPath(current)
			if !ok {
				parent = "/"
			}
			target = joinPath(parent, target)
		}
		next, _ := canonicalizeBest(target)
		if slices.Contains(targets, next) {
			break
		}
		targets = append(targets, next)
		current = next
	}
	return targets
}

type collected struct {
	commands    []commandInfo
	reasons     []string
	operations  []string
	risk        Risk
	matchedRule string
}

func (c *collected) note(risk Risk, reason, rule string) {
	if !slices.Contains(c.reasons, reason) {
		c.reasons = append(c.reasons, reason)
	}
	c.risk = max(c.risk, risk)
	if c.matchedRule == "" {
		c.matchedRule = rule
	}
}

func (c *collected) operate(operation string) {
	if !slices.Contains(c.operations, operation) {
		c.operations = append(c.operations, operation)
	}
}

func (c *collected) finish() Decision {
	if len(c.reasons) == 0 {
		return allowed
	}
	return Decision{Action: GuardAsk, Ask: &Ask{c.risk, c.reasons, c.operations, c.matchedRule}}
}

// errIncomplete has the hard denial prefix so that no mode can pass it.
var errIncomplete = errors.New(hardDenial + ": the shell parser did not read the whole command")

func (g *Guard) collect(script string, depth int, c *collected) error {
	normalized := normalizeWhitespace(script)
	if rule, ok := g.denyMatch(normalized); ok {
		return fmt.Errorf("hard-denied command matched rule %s", quoteRust(rule))
	}
	if normalized == "" {
		return nil
	}
	if depth > maxShellDepth {
		c.note(RiskHigh, "shell nesting limit exceeded", "")
		return nil
	}
	tree, ok := parseShell(script)
	if !ok || !tree.complete {
		return errIncomplete
	}
	if tree.root.HasError() {
		c.note(RiskHigh, unparsedSyntax, "")
	}
	err := walkShell(tree.top(), func(node shellNode, parent *shellNode) error {
		if node.kind() == "command" {
			info, ok := commandInfoOf(node)
			if !ok {
				return nil
			}
			return g.collectCommandInfo(info, depth, c)
		}
		return g.collectOther(node, parent, depth, c)
	})
	if err != nil || !tree.root.HasError() {
		return err
	}
	// The Go and Rust parsers can recover from broken syntax differently, so a
	// command can be absent from the tree. Bash still runs the lines before an
	// error. Check every word for a denied path.
	if reason, ok := g.hardTextDenial(script, Write); ok {
		return errors.New(reason)
	}
	return nil
}

// collectOther handles every node kind except commands.
func (g *Guard) collectOther(node shellNode, parent *shellNode, depth int, c *collected) error {
	switch node.kind() {
	case "test_command":
		original := normalizeWhitespace(node.text())
		if original == "" {
			return nil
		}
		return g.collectCommandInfo(commandInfo{original, original, strings.Fields(original)}, depth, c)
	case "file_redirect":
		return g.collectRedirect(node, c)
	case "heredoc_redirect":
		return g.collectHeredoc(node, parent, depth, c)
	case "process_substitution":
		c.note(RiskHigh, "process substitution is opaque", "")
	case "herestring_redirect":
		c.note(RiskMedium, "redirection", "")
	}
	return nil
}

func (g *Guard) collectHeredoc(node shellNode, parent *shellNode, depth int, c *collected) error {
	c.note(RiskHigh, "heredoc is opaque", "")
	children := node.children()
	at := slices.IndexFunc(children, func(child shellNode) bool { return child.kind() == "heredoc_body" })
	if at < 0 || parent == nil {
		return nil
	}
	body := children[at].text()
	commands := parent.childrenByField("body")
	if len(commands) == 0 {
		return nil
	}
	info, ok := commandInfoOf(commands[0])
	if !ok || len(info.tokens) == 0 || !isShell(commandBasename(info.tokens[0])) {
		return nil
	}
	return g.collectHeredocScript(body, depth, c)
}

func (g *Guard) collectHeredocScript(script string, depth int, c *collected) error {
	if depth >= maxShellDepth {
		c.note(RiskHigh, "shell nesting limit exceeded", "")
		return nil
	}
	tree, ok := parseShell(script)
	if !ok || !tree.complete {
		return errIncomplete
	}
	if tree.root.HasError() {
		c.note(RiskHigh, unparsedSyntax, "")
		if reason, ok := g.hardTextDenial(script, Write); ok {
			return errors.New(reason)
		}
	}
	return walkShell(tree.top(), func(node shellNode, parent *shellNode) error {
		if node.kind() != "command" {
			return g.collectOther(node, parent, depth, c)
		}
		info, ok := commandInfoOf(node)
		if !ok || len(info.tokens) == 0 || !knownPathCommand(commandBasename(info.tokens[0])) {
			return nil
		}
		if inner, ok := shellScript(info.tokens); ok {
			return g.collectNested(inner, depth, c, false)
		}
		return g.checkCommandPaths(info, c)
	})
}

// collectNested checks an inner script. A detached script only adds denials.
func (g *Guard) collectNested(script string, depth int, c *collected, detached bool) error {
	if depth >= maxShellDepth {
		c.note(RiskHigh, "shell nesting limit exceeded", "")
		return nil
	}
	if detached {
		c = &collected{}
	}
	return g.collect(script, depth+1, c)
}

func (g *Guard) collectXargs(inner []string, depth int, c *collected) error {
	inner = unwrapTokens(inner)
	if script, ok := shellScript(inner); ok {
		if err := g.collectNested(script, depth, c, true); err != nil {
			return err
		}
	}
	if joined := strings.Join(inner, " "); joined != "" {
		if err := g.collect(joined, depth+1, &collected{}); err != nil {
			return err
		}
	}
	c.note(RiskHigh, "xargs executes an opaque nested command", "")
	return nil
}

func (g *Guard) collectCommandInfo(info commandInfo, depth int, c *collected) error {
	if form, ok := destructiveGit(info.tokens); ok {
		return fmt.Errorf("the harness does not permit destructive git (%s): %s; inspect with `git show HEAD:path` or `git diff`, or ask the user to perform it as a separate explicit action", form, info.unwrapped)
	}
	for _, text := range []string{info.original, info.unwrapped} {
		if rule, ok := g.denyMatch(text); ok {
			return fmt.Errorf("hard-denied command matched rule %s: %s", quoteRust(rule), text)
		}
	}
	c.operate("run " + info.unwrapped)
	if opaqueInterpreter(info.tokens) {
		literal, err := g.literalInlineScript(info, c)
		if err != nil {
			return err
		}
		if !literal {
			c.note(RiskMedium, "command executes an opaque interpreter or script", "")
		}
	}
	if script, ok := shellScript(info.tokens); ok {
		if err := g.collectNested(script, depth, c, false); err != nil {
			return err
		}
	}
	if inner, ok := xargsInner(info.tokens); ok {
		if err := g.collectXargs(inner, depth, c); err != nil {
			return err
		}
	}
	if err := g.checkCommandPaths(info, c); err != nil {
		return err
	}
	c.commands = append(c.commands, info)
	return nil
}

func (g *Guard) literalInlineScript(info commandInfo, c *collected) (bool, error) {
	if len(info.tokens) != 3 || info.tokens[1] != "-c" || !oneOf(commandBasename(info.tokens[0]), "python", "python3") {
		return false, nil
	}
	paths, ok := literalScriptPaths(info.tokens[2])
	if !ok {
		return false, nil
	}
	for _, path := range paths {
		if err := g.checkShellPath(path, Write, false, c); err != nil {
			return false, err
		}
	}
	return true, nil
}

func (g *Guard) collectRedirect(node shellNode, c *collected) error {
	operator := strings.TrimLeft(strings.TrimSpace(node.text()), "0123456789")
	if end := strings.IndexFunc(operator, func(r rune) bool { return !strings.ContainsRune("<>&|", r) }); end >= 0 {
		operator = operator[:end]
	}
	access := Write
	if operator == "<" || operator == "<&" {
		access = Read
	}
	stores := false
	for _, destination := range node.childrenByField("destination") {
		target := literalShellText(destination)
		if isFileDescriptor(target) || isNullDevice(target) {
			continue
		}
		if access == Write {
			stores = true
			c.operate("redirect write " + target)
		}
		if err := g.checkShellPath(target, access, false, c); err != nil {
			return err
		}
	}
	if stores {
		c.note(RiskMedium, "redirection", "")
	}
	return nil
}

func (g *Guard) checkCommandPaths(info commandInfo, c *collected) error {
	if len(info.tokens) == 0 {
		return nil
	}
	name := commandBasename(info.tokens[0])
	if name == "" || ignoresPathArguments(name) {
		return nil
	}
	if name == "dd" {
		for _, token := range info.tokens[1:] {
			key, value, ok := strings.Cut(token, "=")
			if strings.HasPrefix(token, "-") || !ok || (key != "if" && key != "of") {
				continue
			}
			access := Read
			if key == "of" {
				access = Write
			}
			if err := g.checkShellPath(value, access, false, c); err != nil {
				return err
			}
		}
		return nil
	}
	access := commandAccess(name, info.tokens)
	shellContext := shellContextCommand(name)
	if _, target, ok := targetDirectory(name, info.tokens); ok {
		if err := g.checkShellPath(target, Write, shellContext, c); err != nil {
			return err
		}
	}
	candidates := pathCandidates(name, info.tokens)
	for i, token := range candidates {
		use := access
		if len(candidates) > 1 && oneOf(name, "cp", "install", "ln") {
			use = Read
			if i+1 == len(candidates) {
				use = Write
			}
		}
		if err := g.checkShellPath(token, use, shellContext, c); err != nil {
			return err
		}
	}
	return nil
}

func (g *Guard) checkShellPath(raw string, access Access, shellContext bool, c *collected) error {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return nil
	}
	c.operate(access.verb() + " " + raw)
	resolved, uncertain, err := g.resolvePathText(raw)
	switch {
	case err != nil:
		c.note(RiskHigh, err.Error(), "")
	case uncertain:
		c.note(RiskHigh, "cannot fully resolve path "+quoteRust(raw), "")
	default:
		return g.applyPathRules(resolved, access, shellContext, c)
	}
	return nil
}

func (g *Guard) checkProtected(path string, access Access, c *collected) error {
	rule, ok := g.protectedMatch(path)
	if !ok {
		return nil
	}
	action, label := g.policy.ProtectedRead, "protected read"
	if access == Write {
		action, label = g.policy.ProtectedWrite, "protected write"
	}
	switch action {
	case GuardAllow:
	case GuardAsk:
		c.note(RiskHigh, fmt.Sprintf("%s path matches rule %s: %s", label, quoteRust(rule), lossy(path)), rule)
	default:
		return fmt.Errorf("%s path is denied by rule %s: %s", label, quoteRust(rule), lossy(path))
	}
	return nil
}

func (g *Guard) checkOutside(path string, access Access, shellContext bool, c *collected) error {
	if access == Read && g.policy.OutsideRead != GuardAllow && !hasPathPrefix(path, g.home) {
		c.note(RiskHigh, rootScope, "root_scope")
	}
	type entry struct {
		action GuardAction
		label  string
	}
	actions := []entry{{g.policy.OutsideRead, "outside_read"}}
	risk := RiskMedium
	if access == Write {
		actions = []entry{{g.policy.OutsideWrite, "outside_write"}}
		risk = RiskHigh
	}
	if shellContext {
		actions = append(actions, entry{g.policy.OutsideShell, "outside_shell"})
	}
	// Anything that is not allow or ask denies.
	for _, e := range actions {
		if e.action != GuardAllow && e.action != GuardAsk {
			return fmt.Errorf("path outside the workspace is denied: %s", lossy(path))
		}
	}
	for _, e := range actions {
		if e.action == GuardAsk {
			c.note(risk, fmt.Sprintf("path is outside the workspace (%s): %s", e.label, lossy(path)), e.label)
		}
	}
	return nil
}

func (g *Guard) applyPathRules(path string, access Access, shellContext bool, c *collected) error {
	if isNullDevice(lossy(path)) {
		return nil
	}
	if denial, ok := g.hard.Check(path, access); ok {
		return errors.New(hardDenialReason(path, denial))
	}
	if err := g.checkProtected(path, access, c); err != nil {
		return err
	}
	under := func(root string) bool { return hasPathPrefix(path, root) }
	if under(g.policy.Workspace) || slices.ContainsFunc(g.policy.WritableRoots, under) {
		return nil
	}
	// The raw output captures of the sandbox are there to be read.
	if access == Read && g.sandboxPrivate(path) {
		return nil
	}
	if slices.ContainsFunc(g.policy.ReadOnlyRoots, under) {
		if access == Write {
			return fmt.Errorf("write to a read-only root is denied: %s", lossy(path))
		}
		return nil
	}
	return g.checkOutside(path, access, shellContext, c)
}

// resolvePathText returns the resolved path and whether it is uncertain.
func (g *Guard) resolvePathText(raw string) (string, bool, error) {
	if strings.ContainsRune(raw, 0) {
		return "", false, errors.New("path contains a NUL byte")
	}
	if strings.ContainsAny(raw, "$`") {
		return "", false, fmt.Errorf("path is dynamic: %s", quoteRust(raw))
	}
	expanded := raw
	if raw == "~" || strings.HasPrefix(raw, "~/") {
		home, ok := g.configuredHome()
		if !ok {
			return "", false, errors.New("cannot expand ~ without HOME")
		}
		expanded = home
		if raw != "~" {
			expanded = joinPath(home, raw[2:])
		}
	} else if strings.HasPrefix(raw, "~") {
		return "", false, fmt.Errorf("unsupported tilde path: %s", quoteRust(raw))
	}
	path, uncertain := canonicalizeBest(joinPath(g.policy.Workspace, g.hostSpelling(expanded)))
	return path, uncertain, nil
}

func (g *Guard) protectedMatch(path string) (string, bool) {
	variants := pathVariants(path)
	if relative, ok := stripPathPrefix(path, g.policy.Workspace); ok && relative != "" {
		variants = append(variants, lossy(relative))
	}
	for _, rule := range g.protected {
		if slices.ContainsFunc(variants, rule.match) {
			return rule.pattern, true
		}
	}
	return "", false
}

func (g *Guard) denyMatch(text string) (string, bool) {
	normalized := normalizeWhitespace(text)
	for _, rule := range g.deny {
		if rule.match(normalized) {
			return rule.pattern, true
		}
	}
	return "", false
}
