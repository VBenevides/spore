// Command spore-server starts the harness server, maintenance CLI, or sandbox worker.
package main

import (
	"context"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"os"
	"os/signal"
	"slices"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/server"
)

func main() {
	// Start the workers before any credential or host setup. The server is its
	// own worker, so a release holds no third binary.
	if len(os.Args) > 1 {
		switch os.Args[1] {
		case "--document-worker":
			os.Exit(documents.Main(os.Args[1:]))
		case "--execution-worker":
			if err := sandbox.WorkerMain(); err != nil {
				fmt.Fprintln(os.Stderr, err)
				os.Exit(1)
			}
			return
		}
	}
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, "spore-server: "+err.Error())
		os.Exit(1)
	}
}

func executablePath() string {
	path, err := os.Executable()
	if err != nil {
		return ""
	}
	return path
}

func run() error {
	launched := time.Now()
	args := os.Args[1:]
	for _, arg := range args {
		if arg == "--help" || arg == "-h" {
			fmt.Fprint(os.Stderr, server.HelpText)
			return nil
		}
		if arg == "--version" || arg == "-V" {
			fmt.Printf("spore-server %s\n", models.Version)
			return nil
		}
	}
	defer protocol.TraceExit(true)
	started := protocol.Trace(protocol.TraceStartup)
	launch, err := server.NewLaunch(args)
	if err != nil {
		return err
	}
	config, err := launch.Load()
	if err != nil {
		return err
	}
	options := launch.Options
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	maintenance := server.IsMaintenance(options.Positionals)
	reconciliation := options.PromptID != nil || options.ToolCall != nil || options.Decision != nil || options.Evidence != nil
	if reconciliation && (len(options.Positionals) == 0 || options.Positionals[0] != "reconcile") {
		return errors.New("reconciliation fields require the reconcile command")
	}
	// The prompt and recovery commands run before state preparation.
	if maintenance && slices.Contains([]string{"prompt", "inspect", "reconcile", "branch"}, options.Positionals[0]) {
		_, err := server.RunMaintenance(ctx, &config, options, os.Stdin, os.Stdout, os.Stderr)
		return err
	}
	preparing := time.Now()
	if err := config.PrepareState(); err != nil {
		if !launch.ReadOnlyFallback(err) {
			return err
		}
		config.ForceReadOnlyHost(*launch.ReadOnlyReason)
		options.ReadOnly = true
		if err := config.PrepareState(); err != nil {
			return err
		}
	}
	harness.ApplyModelCatalog(config.StateDir)
	if maintenance {
		_, err := server.RunMaintenance(ctx, &config, options, os.Stdin, os.Stdout, os.Stderr)
		return err
	}
	if err := launch.ApplyDefaults(&config); err != nil {
		return err
	}
	cpus, err := enterCPULimit(&config)
	if err != nil {
		return err
	}
	worker := executablePath()
	configured := []harness.StartupStep{
		{Phase: "Server configuration", Milliseconds: uint64(preparing.Sub(launched).Milliseconds())},
		{Phase: "Initial state preparation", Milliseconds: uint64(time.Since(preparing).Milliseconds())},
	}
	opening := time.Now()
	app, err := harness.OpenApplication(config, worker, options.Resume)
	if err != nil {
		if !launch.ReadOnlyFallback(err) {
			return err
		}
		config.ForceReadOnlyHost(*launch.ReadOnlyReason)
		configured = append(configured, harness.StartupStep{
			Phase: "Initial backend attempt and fallback", Milliseconds: uint64(time.Since(opening).Milliseconds()),
		})
		if app, err = harness.OpenApplication(config, worker, nil); err != nil {
			return err
		}
	}
	app.PrependStartupSteps(configured...)
	server.SetGCTarget(options.Resume != nil || app.AutoResumed())
	if config.ReadOnlyHost {
		fmt.Fprintf(os.Stderr, "READ-ONLY HOST INSPECTION: %s; backend none; tools read+inspect; EXEC unavailable\n",
			config.ReadOnlyReasonText())
	}
	if config.Backend == "none" {
		fmt.Fprintln(os.Stderr, "UNSANDBOXED: commands run with host-user permissions.")
	}
	serverInstance := server.NewServer(app)
	controller := server.NewProxyController(app, config.StateDir)
	// Both run on their own, so startup never waits for them.
	harness.StartModelCatalogRefresh(ctx, &config)
	harness.StartOuroSync(ctx, &config)
	serverInstance.SetProxy(controller)
	serverInstance.ProvisionExtensions()
	serverInstance.SetReload(func(saved map[string]jsontext.Value) (func(), error) {
		launch.Replace(saved)
		next, err := launch.Load()
		if err == nil {
			err = launch.ApplyDefaults(&next)
		}
		if err != nil {
			return nil, err
		}
		if selection, err := next.CPUSelection(); err != nil || !slices.Equal(selection, cpus) {
			return nil, errors.New("a changed CPU limit needs a new Spore process")
		}
		previous := config
		config = next
		return func() { config = previous }, nil
	})
	serverInstance.SetReopen(func(resume *string) (server.Application, error) {
		app, err := harness.OpenApplication(config, worker, resume)
		if err != nil {
			return nil, err // a nil pointer must not become a non-nil interface
		}
		return app, nil
	})
	serverInstance.SetSide(func(resume *string) (server.Application, error) {
		// A detached session must never attach to a main journal by itself.
		detached := config
		detached.AutoResume = false
		app, err := harness.OpenApplication(detached, worker, resume)
		if err != nil {
			return nil, err
		}
		return app, nil
	})
	started()
	return serverInstance.Serve(ctx, os.Stdin, os.Stdout)
}

// enterCPULimit limits this process and its children to the configured CPUs.
// A changed limit replaces the process with the same program and arguments.
func enterCPULimit(config *harness.Config) ([]uint16, error) {
	selection, err := config.CPUSelection()
	if err != nil {
		return nil, err
	}
	if err := sandbox.EnterCPUSession(selection, executablePath(), os.Args[1:]); err != nil {
		return nil, fmt.Errorf("cannot limit the CPUs: %w", err)
	}
	if state, restarted := sandbox.SessionCPUState(); restarted && !state.Strict && selection != nil {
		fmt.Fprintln(os.Stderr, "CPU limit is an affinity mask only; a child process can widen it.")
	}
	return selection, nil
}
