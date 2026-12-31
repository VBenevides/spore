package harness

import (
	"context"
	"encoding/json/jsontext"
	"path/filepath"
	"slices"
	"strings"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

// diagnosticsWrap wraps write and edit when post-edit diagnostics are configured.
func diagnosticsWrap(config *Config, tools []agent.Tool) []agent.Tool {
	wrapped := make([]agent.Tool, len(tools))
	copy(wrapped, tools)
	if len(config.PostEditDiagnostics) == 0 {
		return wrapped
	}
	for index, inner := range wrapped {
		switch inner.Definition().Name {
		case "write", "edit":
			wrapped[index] = &postEditDiagnostics{inner, config}
		}
	}
	return wrapped
}

type postEditDiagnostics struct {
	inner  agent.Tool
	config *Config
}

type collectedDiagnostics struct {
	items   []jsontext.Value
	warning string
}

// ResetSession forwards to the wrapped tool.
func (d *postEditDiagnostics) ResetSession() {
	if inner, ok := d.inner.(agent.SessionResetter); ok {
		inner.ResetSession()
	}
}

// PromptSnippet forwards to the wrapped tool.
func (d *postEditDiagnostics) PromptSnippet() string {
	if inner, ok := d.inner.(agent.Snippeter); ok {
		return inner.PromptSnippet()
	}
	return ""
}

// Hidden forwards to the wrapped tool.
func (d *postEditDiagnostics) Exposed() bool {
	if inner, ok := d.inner.(agent.Hidden); ok {
		return inner.Exposed()
	}
	return true
}

// Definition forwards to the wrapped tool.
func (d *postEditDiagnostics) Definition() models.ToolDefinition { return d.inner.Definition() }

// ReadOnly forwards to the wrapped tool.
func (d *postEditDiagnostics) ReadOnly() bool { return d.inner.ReadOnly() }

func diagnosticExtension(path string) string {
	base := filepath.Base(path)
	dot := strings.LastIndexByte(base, '.')
	if dot <= 0 {
		return ""
	}
	return base[dot+1:]
}

type diagnosticBaseline struct {
	path      string
	server    DiagnosticServer
	collected collectedDiagnostics
	err       error
}

func (d *postEditDiagnostics) baselines(ctx context.Context, arguments object, environment sandbox.Environment) []diagnosticBaseline {
	var paths []string
	if files, ok := objectArray(arguments, "files"); ok {
		for _, file := range files {
			if item, ok := parseObject(file); ok {
				if path, ok := objectString(item, "path"); ok {
					paths = append(paths, path)
				}
			}
		}
	} else if path, ok := objectString(arguments, "path"); ok {
		paths = append(paths, path)
	}
	seen := map[string]bool{}
	var baselines []diagnosticBaseline
	for _, path := range paths {
		server, configured := d.config.PostEditDiagnostics[diagnosticExtension(path)]
		if !configured || seen[path] {
			continue
		}
		seen[path] = true
		collected, err := d.collect(ctx, server, path, environment)
		baselines = append(baselines, diagnosticBaseline{path, server, collected, err})
	}
	return baselines
}

func (d *postEditDiagnostics) collect(ctx context.Context, server DiagnosticServer, path string, environment sandbox.Environment) (collectedDiagnostics, error) {
	var none collectedDiagnostics
	if err := policy.NewToolPolicy(d.config.Mode, d.config.Tools...).Authorize(ctx, "lsp", false); err != nil {
		return none, err
	}
	arguments := mustJSON(map[string]any{
		"configuration": server.Configuration, "server": server.Server, "path": path,
		"language": server.Language, "action": "diagnostics",
	})
	output, err := NewLsp(d.config).Execute(ctx, arguments, environment)
	if err != nil {
		return none, err
	}
	response, ok := parseObject([]byte(output))
	if !ok {
		return none, webFailed("invalid diagnostic response")
	}
	resultRaw, present := response["result"]
	if !present {
		return none, webFailed("language server did not return full diagnostics")
	}
	var items []jsontext.Value
	foundItems := false
	if result, ok := parseArray(resultRaw); ok {
		items, foundItems = result, true
	} else if result, ok := parseObject(resultRaw); ok {
		if list, ok := objectArray(result, "items"); ok {
			items, foundItems = list, true
		}
	}
	if !foundItems {
		return none, webFailed("language server did not return full diagnostics")
	}
	if len(items) > 200 {
		return none, webFailed("diagnostic count exceeds 200")
	}
	for _, item := range items {
		object, ok := parseObject(item)
		if !ok {
			return none, webFailed("invalid diagnostic item")
		}
		if _, ok := objectString(object, "message"); !ok {
			return none, webFailed("invalid diagnostic item")
		}
		if _, ok := objectObject(object, "range"); !ok {
			return none, webFailed("invalid diagnostic item")
		}
	}
	warning, _ := objectString(response, "server_stderr")
	return collectedDiagnostics{items: slices.Clone(items), warning: warning}, nil
}

func canonicalDiagnostic(item jsontext.Value) string {
	value := item.Clone()
	if value.Canonicalize() == nil {
		return string(value)
	}
	return string(item)
}

func buildDiagnosticsReport(baseline diagnosticBaseline, current collectedDiagnostics, currentErr error) map[string]any {
	if currentErr != nil {
		return map[string]any{"write_succeeded": true, "diagnostics_unavailable": currentErr.Error()}
	}
	var known map[string]bool
	baselineError := any(nil)
	if baseline.err != nil {
		baselineError = baseline.err.Error()
	} else {
		known = make(map[string]bool, len(baseline.collected.items))
		for _, item := range baseline.collected.items {
			known[canonicalDiagnostic(item)] = true
		}
	}
	added := []jsontext.Value{}
	unclassified := []jsontext.Value{}
	existing := 0
	for _, item := range current.items {
		if known == nil {
			unclassified = append(unclassified, item)
		} else if known[canonicalDiagnostic(item)] {
			existing++
		} else {
			added = append(added, item)
		}
	}
	report := map[string]any{
		"write_succeeded": true, "new": added, "existing_count": existing,
		"unclassified": unclassified, "baseline_error": baselineError,
	}
	if current.warning != "" {
		report["diagnostics_warning"] = current.warning
	}
	return report
}

// Execute runs the mutation once and appends a bounded diagnostic report.
func (d *postEditDiagnostics) Execute(ctx context.Context, data jsontext.Value, environment sandbox.Environment) (string, error) {
	arguments := members(data)
	_, isBatch := objectArray(arguments, "files")
	baselines := d.baselines(ctx, arguments, environment)
	if len(baselines) == 0 {
		return d.inner.Execute(ctx, data, environment)
	}
	if ctx.Err() != nil {
		return "", sandbox.ErrCancelled
	}
	written, err := d.inner.Execute(ctx, data, environment)
	if err != nil {
		return "", err
	}
	reports := make([]map[string]any, 0, len(baselines))
	for _, baseline := range baselines {
		current, collectErr := d.collect(ctx, baseline.server, baseline.path, environment)
		report := buildDiagnosticsReport(baseline, current, collectErr)
		if isBatch {
			report["path"] = baseline.path
		}
		reports = append(reports, report)
	}
	var report any
	if isBatch {
		report = map[string]any{"write_succeeded": true, "files": reports}
	} else {
		report = reports[len(reports)-1]
	}
	encoded := string(mustJSON(report))
	if len(encoded) > 12_000 {
		encoded = string(mustJSON(map[string]any{
			"write_succeeded":         true,
			"diagnostics_unavailable": "diagnostic report exceeds 12000 bytes; use the explicit LSP tool",
		}))
	}
	return written + "\n[diagnostics]\n" + encoded, nil
}
