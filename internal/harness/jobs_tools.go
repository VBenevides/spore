// The jobs and service model tools.
package harness

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"strings"
	"sync/atomic"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// JobTool starts awaited jobs.
type JobTool struct {
	jobs   *Jobs
	policy policy.ToolPolicy
	// budget warns about longer timeouts. Zero means no budget. A saved
	// setting can change it while the tool lives.
	budget *atomic.Uint64
}

// NewJobTool shares the budget with its owner. A nil budget disables it.
func NewJobTool(jobs *Jobs, toolPolicy policy.ToolPolicy, budget *atomic.Uint64) *JobTool {
	if budget == nil {
		budget = new(atomic.Uint64)
	}
	return &JobTool{jobs, toolPolicy, budget}
}

func authorizeJobTool(ctx context.Context, toolPolicy policy.ToolPolicy, name string) error {
	err := toolPolicy.Authorize(ctx, name, false)
	switch {
	case err == nil:
		return nil
	case errors.Is(err, policy.ErrCancelled):
		return sandbox.ErrCancelled
	}
	return questionDenied(strings.TrimPrefix(err.Error(), policy.ErrDenied.Error()+": "))
}

// jobError keeps tool errors and reports manager errors as storage failures.
func jobError(err error) error {
	if _, ok := errors.AsType[*sandbox.Error](err); ok || err == nil {
		return err
	}
	return &sandbox.Error{Kind: sandbox.KindIO, Message: err.Error()}
}

func jobResultJSON(value any, err error) (string, error) {
	if err != nil {
		return "", jobError(err)
	}
	return string(mustJSON(value)), nil
}

type jobArguments struct {
	protocol.Closed
	Action string `json:"action"`
	// Session is accepted from older clients and must name the active session.
	Session *string `json:"session"`
	ID      *string `json:"id"`
	Command *string `json:"command"`
	// Signed, so that -1 reaches the range message.
	TimeoutMS *int64    `json:"timeout_ms"`
	DependsOn *[]string `json:"depends_on"`
}

func optionalText(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

func checkJobSession(jobs *Jobs, tool string, supplied *string) error {
	if current := jobs.Session(); supplied != nil && *supplied != current {
		return questionDenied(fmt.Sprintf("%s binds the active session automatically; supplied session %q does not match %q",
			tool, *supplied, current))
	}
	return nil
}

// fields checks that an action carries only the fields it accepts, and reports
// whether it needs a job id.
func (a *jobArguments) fields() (bool, error) {
	start, needsID := false, true
	switch a.Action {
	case "start":
		start = true
	case "wait":
		return false, questionDenied("jobs wait is not an action; jobs start now returns the terminal result and its output")
	case "status", "output", "cancel":
	case "list":
		needsID = false
	default:
		return false, questionDenied("unknown managed job action")
	}
	accepted := []string{"action"}
	if start {
		accepted = append(accepted, "command", "timeout_ms")
	}
	if needsID {
		accepted = append(accepted, "id")
	}
	if start {
		accepted = append(accepted, "depends_on")
	}
	var unexpected []string
	for _, field := range []struct {
		refused bool
		name    string
	}{
		{!start && a.Command != nil, "command"},
		{!start && a.TimeoutMS != nil, "timeout_ms"},
		{a.Action == "list" && a.ID != nil, "id"},
		{!start && a.DependsOn != nil, "depends_on"},
	} {
		if field.refused {
			unexpected = append(unexpected, field.name)
		}
	}
	if len(unexpected) > 0 {
		return false, questionDenied(fmt.Sprintf("jobs %s does not accept %s; accepted fields: %s",
			a.Action, strings.Join(unexpected, ", "), strings.Join(accepted, ", ")))
	}
	return needsID, nil
}

// Definition of the jobs tool.
func (*JobTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{
		Name:        "jobs",
		Description: "Session jobs. start requires id/command; blocks with saved output. Other actions need id; list does not. EXEC/bash.",
		Parameters:  jsontext.Value(`{"type":"object","required":["action"],"properties":{"action":{"type":"string","enum":["start","status","output","cancel","list"]},"id":{"type":"string"},"command":{"type":"string"},"depends_on":{"type":"array","maxItems":8,"items":{"type":"string"},"description":"start: running ids"},"timeout_ms":{"type":"integer","minimum":1,"maximum":86400000,"default":600000}}}`),
	}
}

// ReadOnly is false.
func (*JobTool) ReadOnly() bool { return false }

// Execute runs one jobs action.
func (t *JobTool) Execute(ctx context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	if err := authorizeJobTool(ctx, t.policy, "jobs"); err != nil {
		return "", err
	}
	var args jobArguments
	if err := protocol.Decode(arguments, &args); err != nil {
		return "", questionDenied(err.Error())
	}
	if err := checkJobSession(t.jobs, "jobs", args.Session); err != nil {
		return "", err
	}
	needsID, err := args.fields()
	if err != nil {
		return "", err
	}
	id := optionalText(args.ID)
	if needsID && id == "" {
		return "", questionDenied("jobs " + args.Action + " requires a non-empty id")
	}
	if args.Action == "start" && optionalText(args.Command) == "" {
		return "", questionDenied("jobs start requires a non-empty command")
	}
	session := t.jobs.Session()
	switch args.Action {
	case "start":
		return t.startAndWait(ctx, session, id, &args)
	case "list":
		return jobResultJSON(t.jobs.List(session))
	case "status":
		return jobResultJSON(t.jobs.Status(session, id))
	case "output":
		return jobResultJSON(t.jobs.Output(session, id))
	}
	return jobResultJSON(t.jobs.Cancel(session, id))
}

// startAndWait awaits the job inside the turn.
func (t *JobTool) startAndWait(ctx context.Context, session, id string, args *jobArguments) (string, error) {
	if err := authorizeJobTool(ctx, t.policy, "bash"); err != nil {
		return "", err
	}
	timeout := uint64(600_000)
	if args.TimeoutMS != nil {
		timeout = uint64(max(*args.TimeoutMS, 0))
	}
	var dependsOn []string
	if args.DependsOn != nil {
		dependsOn = *args.DependsOn
	}
	started, err := t.jobs.Start(session, id, optionalText(args.Command), timeout, dependsOn)
	if err != nil {
		return "", jobError(err)
	}
	// A job keeps the budget that applied when it started.
	budget := t.budget.Load()
	// A stop can arrive between the authorization and the start.
	if ctx.Err() != nil {
		_, _ = t.jobs.Cancel(session, started.ID)
		return "", sandbox.ErrCancelled
	}
	// The job deadline bounds the wait, and the grace covers a shutdown.
	summary, err := t.jobs.Wait(ctx, session, id, min(timeout+15_000, MaxJobWaitMS))
	if err != nil {
		_, _ = t.jobs.Cancel(session, id)
		return "", jobError(err)
	}
	value, _ := parseObject(mustJSON(summary))
	if budget > 0 && timeout > budget {
		value["warning"] = mustJSON(fmt.Sprintf(
			"timeout_ms %d is above the %d ms job budget. This is a warning only; the job still ran.", timeout, budget))
	}
	if summary.Status != protocol.JobRunning {
		result, err := t.jobs.Output(session, id)
		if err != nil {
			return "", jobError(err)
		}
		value["output"], value["error"] = mustJSON(result.Output), mustJSON(result.Error)
	}
	return jobResultJSON(value, nil)
}

// ServiceTool manages long-lived services.
type ServiceTool struct {
	jobs   *Jobs
	policy policy.ToolPolicy
}

// NewServiceTool creates the service tool.
func NewServiceTool(jobs *Jobs, toolPolicy policy.ToolPolicy) *ServiceTool {
	return &ServiceTool{jobs, toolPolicy}
}

type serviceArguments struct {
	protocol.Closed
	Action  string  `json:"action"`
	Session *string `json:"session"`
	ID      *string `json:"id"`
	Command *string `json:"command"`
	// All stops every live service of the session. Only for stop.
	All *bool `json:"all"`
}

// Definition of the service tool.
func (*ServiceTool) Definition() models.ToolDefinition {
	return models.ToolDefinition{
		Name:        "service",
		Description: "Session daemons. start: id/command, returns immediately. stop/output: id; stop all:true omits id. EXEC/bash.",
		Parameters:  jsontext.Value(`{"type":"object","required":["action"],"properties":{"action":{"type":"string","enum":["start","stop","list","output"]},"id":{"type":"string"},"all":{"type":"boolean"},"command":{"type":"string"}}}`),
	}
}

// ReadOnly is false.
func (*ServiceTool) ReadOnly() bool { return false }

// Execute runs one service action.
func (t *ServiceTool) Execute(ctx context.Context, arguments jsontext.Value, _ sandbox.Environment) (string, error) {
	if err := authorizeJobTool(ctx, t.policy, "service"); err != nil {
		return "", err
	}
	var args serviceArguments
	if err := protocol.Decode(arguments, &args); err != nil {
		return "", questionDenied(err.Error())
	}
	if err := checkJobSession(t.jobs, "service", args.Session); err != nil {
		return "", err
	}
	session, id := t.jobs.Session(), optionalText(args.ID)
	switch args.Action {
	case "list":
		if args.ID != nil {
			return "", questionDenied("service list does not accept id")
		}
		all, err := t.jobs.List(session)
		services := []protocol.JobSummary{}
		for _, summary := range all {
			if summary.Kind == protocol.KindService {
				services = append(services, summary)
			}
		}
		return jobResultJSON(services, err)
	case "start", "stop", "output":
	default:
		return "", questionDenied("unknown service action")
	}
	if args.All != nil && args.Action != "stop" {
		return "", questionDenied("service all is valid only for stop")
	}
	if args.Action == "stop" && args.All != nil && *args.All {
		if args.ID != nil {
			return "", questionDenied("service stop accepts id or all, not both")
		}
		return jobResultJSON(t.jobs.StopAllServices())
	}
	if id == "" {
		return "", questionDenied("service " + args.Action + " requires a non-empty id")
	}
	if args.Action != "start" {
		summary, err := t.jobs.Status(session, id)
		if err != nil {
			return "", jobError(err)
		}
		if summary.Kind != protocol.KindService {
			return "", questionDenied(id + " is a job, not a service")
		}
		if args.Action == "stop" {
			return jobResultJSON(t.jobs.Cancel(session, id))
		}
		return jobResultJSON(t.jobs.Output(session, id))
	}
	if optionalText(args.Command) == "" {
		return "", questionDenied("service start requires a non-empty command")
	}
	if err := authorizeJobTool(ctx, t.policy, "bash"); err != nil {
		return "", err
	}
	started, err := t.jobs.StartService(session, id, *args.Command)
	if ctx.Err() != nil {
		_, _ = t.jobs.Cancel(session, id)
		return "", sandbox.ErrCancelled
	}
	return jobResultJSON(started, err)
}
