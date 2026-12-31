package server

import (
	"bufio"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"syscall"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
)

// MaintenanceOptions carries parsed CLI flags for a maintenance command.
type MaintenanceOptions struct {
	Positionals []string
	Select      *string
	Remove      *string
	Method      *string
	Refresh     bool
	ReadOnly    bool
	Resume      *string
	Session     *string
	Tokens      *uint64
	Retries     *uint32
	Expected    *uint64
	Page        *uint64
	Name        *string
	PromptID    *uint64
	ToolCall    *string
	Decision    *string
	Evidence    *string
}

func (o MaintenanceOptions) rejectMethod() error {
	if o.Method != nil {
		return errors.New("--method requires login opencode-go")
	}
	return nil
}

func (o MaintenanceOptions) readOnlyWrite() bool {
	if !o.ReadOnly {
		return false
	}
	if len(o.Positionals) == 0 {
		return false
	}
	switch o.Positionals[0] {
	case "logout", "key", "login":
		return true
	case "accounts":
		return o.Select != nil || o.Remove != nil
	case "models", "catalog":
		return o.Refresh
	}
	// Prompt, goal, and recovery commands work on a read-only host.
	return false
}

func writeJSONLine(out io.Writer, value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	_, err = out.Write(append(data, '\n'))
	return err
}

// IsMaintenance reports whether positionals name a maintenance command.
func IsMaintenance(positionals []string) bool {
	if len(positionals) == 0 {
		return false
	}
	switch positionals[0] {
	case "login", "logout", "key", "accounts", "models", "catalog", "prompt",
		"inspect", "reconcile", "goal", "branch":
		return true
	}
	return false
}

// RunMaintenance executes one bounded CLI command and reports whether the
// command completed without errors.
func RunMaintenance(ctx context.Context, config *harness.Config, options MaintenanceOptions, input io.Reader, output, diagnostics io.Writer) (bool, error) {
	if !IsMaintenance(options.Positionals) {
		return false, nil
	}
	if options.readOnlyWrite() {
		return true, errors.New("read-only host inspection does not allow credential or model writes")
	}
	command := options.Positionals[0]
	operand := func(index int, label string) (string, error) {
		if len(options.Positionals) <= index {
			return "", errors.New(label)
		}
		return options.Positionals[index], nil
	}
	recovery := command == "inspect" || command == "reconcile" || command == "branch"
	if recovery && (options.Resume != nil || config.Script != nil) {
		return true, errors.New("recovery commands cannot run a provider, prompt, or login")
	}
	if (command == "inspect" || command == "reconcile") &&
		(options.Expected != nil || options.Page != nil || options.Name != nil) {
		return true, errors.New("--expected-records, --page, and --name require branch")
	}
	switch command {
	case "login", "logout", "key", "accounts", "models":
		name, err := operand(1, "authentication command needs a provider")
		if err != nil {
			return true, err
		}
		kind, ok := models.ParseKind(name)
		if !ok {
			return true, errors.New("provider must be openai, openai-compatible, oapi_{name}, anthropic, codex, claude, commandcode, commandcode-sub, opencode, or opencode-go")
		}
		if err := harness.EnsureLayout(config.StateDir); err != nil {
			return true, err
		}
		return true, runAuthCommand(ctx, config, command, kind, options, input, output, diagnostics)
	case "catalog":
		if err := harness.EnsureLayout(config.StateDir); err != nil {
			return true, err
		}
		return true, runCatalog(ctx, config, output, options.Refresh)
	case "prompt":
		return true, runPromptCommand(config, options, output)
	case "goal":
		return true, runGoalCommand(config, options, output)
	case "branch":
		return true, runBranchCommand(config, options, output)
	case "reconcile":
		return true, runReconcile(config, options, output)
	case "inspect":
		return true, runInspect(config, options, output)
	}
	return false, nil
}

func readLineBounded(input io.Reader) (string, error) {
	reader := bufio.NewReader(io.LimitReader(input, 16385))
	line, err := reader.ReadString('\n')
	if err != nil && !errors.Is(err, io.EOF) {
		return "", err
	}
	return line, nil
}

func runAuthCommand(ctx context.Context, config *harness.Config, command string, kind models.Kind, options MaintenanceOptions, input io.Reader, output, diagnostics io.Writer) error {
	store := harness.CredentialStore(config.StateDir)
	id := kind.CredentialID()
	switch command {
	case "logout":
		if err := options.rejectMethod(); err != nil {
			return err
		}
		if err := store.Remove(id); err != nil {
			return err
		}
		_, err := fmt.Fprintf(diagnostics, "Credentials removed for %s.\n", id)
		return err
	case "key":
		if options.Method != nil {
			return errors.New("unsupported login method; use `login opencode-go --method oauth` for OAuth")
		}
		if kind.Subscription() {
			return errors.New("use login for subscription providers")
		}
		if _, err := fmt.Fprintln(diagnostics, "Read API key from stdin; do not put it in a command argument."); err != nil {
			return err
		}
		line, err := readLineBounded(input)
		if err != nil {
			return err
		}
		trimmed := strings.TrimSpace(line)
		key, err := models.ResolveKey(&trimmed, nil, nil)
		if err != nil {
			return err
		}
		account, err := store.UpsertAccount(id, models.NewAPIKey(key.Expose()))
		if err != nil {
			return err
		}
		_, err = fmt.Fprintf(diagnostics, "API key saved as %s.\n", account.ID)
		return err
	case "accounts":
		if err := options.rejectMethod(); err != nil {
			return err
		}
		if options.Select != nil && options.Remove != nil {
			return errors.New("accounts accepts one of --select or --remove")
		}
		if options.Select != nil {
			if err := store.Select(id, *options.Select); err != nil {
				return err
			}
			_, err := fmt.Fprintf(output, "Selected %s for %s.\n", *options.Select, id)
			return err
		}
		if options.Remove != nil {
			removed, err := store.RemoveAccount(id, *options.Remove)
			if err != nil {
				return err
			}
			if !removed {
				return errors.New("account does not exist")
			}
			_, err = fmt.Fprintf(output, "Removed %s from %s. Secret material was deleted.\n", *options.Remove, id)
			return err
		}
		snapshot, err := store.Snapshot()
		if err != nil {
			return err
		}
		return writeJSONLine(output, snapshot.Infos(id))
	case "models":
		if err := options.rejectMethod(); err != nil {
			return err
		}
		if options.Select != nil || options.Remove != nil {
			return errors.New("models accepts only --refresh")
		}
		environment, present := os.LookupEnv(kind.APIKeyVariable())
		var env *string
		if present {
			env = &environment
		}
		endpoint := config.Endpoint
		if _, compatible := kind.Endpoint(); compatible {
			endpoint = config.EndpointFor(kind)
		}
		report, err := harness.ListDiscoveredModelsBlocking(kind, config.StateDir, env, endpoint, options.Refresh)
		if err != nil {
			return err
		}
		return writeJSONLine(output, report)
	case "login":
		if options.Select != nil || options.Remove != nil || options.Refresh {
			return errors.New("--select, --remove, and --refresh require a command")
		}
		if kind == models.OpenCodeGo {
			method := "oauth"
			if options.Method != nil {
				method = *options.Method
			}
			if method != "oauth" {
				return fmt.Errorf("unsupported login method %s for opencode-go; use oauth or `key opencode-go` for an API key", method)
			}
			if err := loginOpenCodeGo(ctx, config, output); err != nil {
				return err
			}
			_, err := fmt.Fprintln(output, "OpenCode Go connected.")
			return err
		}
		if options.Method != nil {
			return errors.New("--method is only supported for login opencode-go")
		}
		if kind.IsCommandCode() {
			if _, err := fmt.Fprintf(diagnostics, "Open %s and copy a Provider API key.\n", "https://commandcode.ai/studio"); err != nil {
				return err
			}
			if _, err := fmt.Fprintln(diagnostics, "Read a Command Code API key from stdin; do not put it in a command argument."); err != nil {
				return err
			}
			line, err := readLineBounded(input)
			if err != nil {
				return err
			}
			key, err := models.ResolveKey(ptr(strings.TrimSpace(line)), nil, nil)
			if err != nil {
				return err
			}
			account, err := store.UpsertAccount(id, models.NewAPIKey(key.Expose()))
			if err != nil {
				return err
			}
			_, err = fmt.Fprintf(diagnostics, "%s key saved as %s.\n", kind.CredentialID(), account.ID)
			return err
		}
		flow, err := models.BeginOAuth(kind)
		if err != nil {
			return err
		}
		if _, err := fmt.Fprintf(diagnostics, "Open this URL in your browser:\n%s\nPaste the full redirect URL or code#state here. Do not paste it into the agent conversation.\n", flow.AuthorizationURL()); err != nil {
			return err
		}
		line, err := readLineBounded(input)
		if err != nil {
			return err
		}
		credential, err := flow.Exchange(ctx, strings.TrimSpace(line))
		if err != nil {
			return err
		}
		account, err := store.UpsertAccount(id, credential)
		if err != nil {
			return err
		}
		_, err = fmt.Fprintf(diagnostics, "Subscription login saved as %s.\n", account.ID)
		return err
	}
	return nil
}

func ptr[T any](value T) *T { return &value }

func loginOpenCodeGo(ctx context.Context, config *harness.Config, output io.Writer) error {
	flow, err := models.NewDeviceFlow(models.OpenCodeGo)
	if err != nil {
		return err
	}
	authorization, err := flow.Start(ctx)
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintf(output, "OpenCode Go device login\nUser code: %s\nComplete login at: %s\n", authorization.UserCode, authorization.VerificationURL); err != nil {
		return err
	}
	credential, err := flow.Wait(ctx, authorization)
	if ctx.Err() != nil {
		return errors.New("OpenCode Go login cancelled")
	}
	if err != nil {
		if strings.Contains(err.Error(), "device authorization was denied") {
			return errors.New("OpenCode Go device authorization was denied")
		}
		return err
	}
	store := harness.CredentialStore(config.StateDir)
	provider := models.OpenCodeGo.CredentialID()
	account, err := store.UpsertAccount(provider, credential)
	if err != nil {
		return err
	}
	if err := store.Select(provider, account.ID); err != nil {
		return err
	}
	_, err = fmt.Fprintf(output, "Signed in to OpenCode Go as account %s.\n", account.ID)
	return err
}

func runCatalog(ctx context.Context, config *harness.Config, output io.Writer, refresh bool) error {
	status, err := harness.ModelCatalogStatus(ctx, config.StateDir, refresh)
	if err != nil {
		return err
	}
	return writeJSONLine(output, status)
}

func readPromptFile(path string) (_ string, failure error) {
	// A device or a pipe must not block or fill the memory.
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", fmt.Errorf("cannot read prompt file %s: %w", path, err)
	}
	defer func() {
		if err := file.Close(); failure == nil {
			failure = err
		}
	}()
	info, err := file.Stat()
	if err != nil {
		return "", err
	}
	if !info.Mode().IsRegular() {
		return "", errors.New("prompt file must be a regular file")
	}
	data, err := io.ReadAll(io.LimitReader(file, int64(harness.MaxCustomBytes)+1))
	if err != nil {
		return "", err
	}
	if len(data) > harness.MaxCustomBytes {
		return "", fmt.Errorf("system prompt customization exceeds %d bytes", harness.MaxCustomBytes)
	}
	if !validUTF8(data) {
		return "", errors.New("prompt file must be UTF-8")
	}
	return string(data), nil
}

func validUTF8(data []byte) bool {
	return strings.ToValidUTF8(string(data), "\x00") == string(data)
}

func runPromptCommand(config *harness.Config, options MaintenanceOptions, output io.Writer) error {
	if len(options.Positionals) < 2 {
		return errors.New("prompt needs show, set FILE, or reset")
	}
	if options.Resume != nil {
		return errors.New("prompt commands cannot run a session or recovery operation")
	}
	if options.PromptID != nil || options.ToolCall != nil || options.Decision != nil || options.Evidence != nil {
		return errors.New("prompt commands do not accept reconciliation fields")
	}
	if options.Expected != nil || options.Page != nil || options.Name != nil {
		return errors.New("prompt commands do not accept reconciliation fields")
	}
	action := options.Positionals[1]
	switch action {
	case "show":
		if err := config.PrepareState(); err != nil {
			return err
		}
		view, err := harness.PromptInspection(config)
		if err != nil {
			return err
		}
		if _, err := io.WriteString(output, view.System); err != nil {
			return err
		}
		if !strings.HasSuffix(view.System, "\n") {
			_, err := io.WriteString(output, "\n")
			return err
		}
		return nil
	case "set":
		if len(options.Positionals) < 3 {
			return errors.New("prompt set needs a FILE")
		}
		text, err := readPromptFile(options.Positionals[2])
		if err != nil {
			return err
		}
		if err := config.PrepareState(); err != nil {
			return err
		}
		if err := harness.SetCustomization(config, text); err != nil {
			return err
		}
		_, err = fmt.Fprintf(output, "System prompt customization set at %s.\n", harness.CustomizationPath(config))
		return err
	case "reset":
		if err := config.PrepareState(); err != nil {
			return err
		}
		changed, err := harness.ResetCustomization(config)
		if err != nil {
			return err
		}
		message := "No system prompt customization was present."
		if changed {
			message = "System prompt customization removed."
		}
		_, err = fmt.Fprintln(output, message)
		return err
	default:
		return fmt.Errorf("unknown prompt command %s; use show, set FILE, or reset", action)
	}
}

func runGoalCommand(config *harness.Config, options MaintenanceOptions, output io.Writer) error {
	if options.Session == nil {
		return errors.New("goal commands need --session SESSION")
	}
	goals, err := harness.SessionGoals(config.StateDir, *options.Session)
	if err != nil {
		return err
	}
	defaults := harness.DefaultGoalBudget()
	budget := defaults
	if options.Tokens != nil {
		budget.MaxTokens = *options.Tokens
	}
	if options.Retries != nil {
		budget.MaxRetries = *options.Retries
	}
	action := "status"
	index := 1
	if len(options.Positionals) > 1 && !strings.HasPrefix(options.Positionals[1], "--") {
		action = options.Positionals[1]
		index = 2
	}
	operand := ""
	if len(options.Positionals) > index {
		operand = options.Positionals[index]
	}
	var goal *harness.Goal
	switch action {
	case "status":
		loaded, err := goals.Load()
		if err != nil {
			return err
		}
		goal = loaded
	case "start":
		if operand == "" {
			return errors.New("goal start needs an objective")
		}
		started, err := goals.Start(operand, budget, nil)
		if err != nil {
			return err
		}
		goal = &started
	case "complete":
		if operand == "" {
			return errors.New("goal complete needs one durable output")
		}
		completed, err := goals.Complete([]string{operand})
		if err != nil {
			return err
		}
		goal = &completed
	case "pause":
		paused, err := goals.Pause()
		if err != nil {
			return err
		}
		goal = &paused
	case "resume":
		resumed, err := goals.Resume()
		if err != nil {
			return err
		}
		goal = &resumed
	case "stop":
		reason := operand
		if reason == "" {
			reason = "stopped by operator"
		}
		stopped, err := goals.Stop(reason)
		if err != nil {
			return err
		}
		goal = &stopped
	default:
		return fmt.Errorf("unknown goal command %s", action)
	}
	if goal == nil {
		_, err := io.WriteString(output, "null\n")
		return err
	}
	return writeJSONLine(output, goal)
}

func runBranchCommand(config *harness.Config, options MaintenanceOptions, output io.Writer) error {
	if len(options.Positionals) < 2 {
		return errors.New("recovery command needs a session identity")
	}
	session := options.Positionals[1]
	if options.PromptID != nil || options.ToolCall != nil || options.Decision != nil || options.Evidence != nil {
		return errors.New("branch does not accept reconciliation fields")
	}
	if options.Expected == nil {
		return errors.New("branch requires --expected-records to confirm the complete source boundary")
	}
	if options.Page != nil {
		fork, err := harness.BranchCreatePage(config.StateDir, session, *options.Page, *options.Expected, options.Name)
		if err != nil {
			return err
		}
		return writeJSONLine(output, map[string]any{
			"session": fork.Session, "source": fork.Source, "page": fork.Page,
			"prompt_id": fork.PromptID, "records": fork.Records, "label": fork.Label,
			"tools_replayed": false,
		})
	}
	if options.Name != nil {
		return errors.New("--name requires --page")
	}
	id, err := harness.BranchCreate(config.StateDir, session, *options.Expected)
	if err != nil {
		return err
	}
	return writeJSONLine(output, map[string]any{"session": id, "source": session, "tools_replayed": false})
}

func runReconcile(config *harness.Config, options MaintenanceOptions, output io.Writer) (failure error) {
	if len(options.Positionals) < 2 {
		return errors.New("recovery command needs a session identity")
	}
	sessionID := options.Positionals[1]
	if options.PromptID == nil || options.ToolCall == nil || options.Decision == nil || options.Evidence == nil {
		return errors.New("reconcile needs --prompt-id, --tool-call, --decision, and --evidence")
	}
	decision := harness.Decision(*options.Decision)
	if decision == "not-run" {
		decision = harness.DecisionNotRun
	} else if decision != harness.DecisionCompleted {
		return errors.New("--decision must be completed or not-run")
	}
	evidence, err := harness.ReadEvidence(*options.Evidence)
	if err != nil {
		return err
	}
	session, err := harness.OpenRecovery(config.StateDir, sessionID)
	if err != nil {
		return err
	}
	defer func() {
		if err := session.Close(); failure == nil {
			failure = err
		}
	}()
	if err := harness.Reconcile(session, *options.PromptID, *options.ToolCall, decision, evidence); err != nil {
		return err
	}
	if err := session.Close(); err != nil {
		return err
	}
	_, err = fmt.Fprintln(output, "Reconciliation saved. No tool was replayed.")
	return err
}

func runInspect(config *harness.Config, options MaintenanceOptions, output io.Writer) (failure error) {
	if len(options.Positionals) < 2 {
		return errors.New("recovery command needs a session identity")
	}
	sessionID := options.Positionals[1]
	session, err := harness.OpenRecovery(config.StateDir, sessionID)
	if err != nil {
		return err
	}
	defer func() {
		if err := session.Close(); failure == nil {
			failure = err
		}
	}()
	uncertain, err := harness.InspectReconciliation(session.Records())
	if err != nil {
		return err
	}
	if uncertain == nil {
		uncertain = []harness.Uncertain{}
	}
	report, err := json.Marshal(uncertain, jsontext.WithIndent("  "))
	if err != nil {
		return err
	}
	_, err = fmt.Fprintf(output, "%s\n", report)
	return err
}
