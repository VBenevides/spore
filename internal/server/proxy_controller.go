package server

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"net"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const proxyStopTimeout = 3 * time.Second

// proxyEditRestriction is the settings window text for errProxyEdits.
const proxyEditRestriction = "Disable the API proxy before edits"

var errProxyEdits = errors.New("disable the API proxy before edits")

// ProxyController owns the optional loopback API listener of one server.
type ProxyController struct {
	mu       sync.Mutex
	app      Application
	stateDir string
	owner    *Owner
	reports  *Reports
}

// NewProxyController creates a disabled controller.
func NewProxyController(app Application, stateDir string) *ProxyController {
	return &ProxyController{app: app, stateDir: stateDir}
}

// Enabled reports whether any process serves this state directory. An unknown
// state counts as enabled, so edits stay locked.
func (p *ProxyController) Enabled() bool {
	running, err := proxyRunning(p.stateDir)
	return running || err != nil
}

func (p *ProxyController) report() (map[string]any, error) {
	p.mu.Lock()
	if p.reports != nil {
		p.reports.Flush()
	}
	p.mu.Unlock()
	data, _, err := ProxyReport(p.stateDir)
	if err != nil || data == nil {
		return nil, err
	}
	var report map[string]any
	return report, json.Unmarshal(data, &report)
}

func (p *ProxyController) status() map[string]any {
	config := p.app.Config().APIProxy
	status, err := p.report()
	switch {
	case err != nil:
		return map[string]any{"enabled": p.Enabled(), "error": "Shared API proxy status is unavailable"}
	case status == nil:
		return map[string]any{
			"enabled": false, "host": "127.0.0.1", "port": config.Port, "configuration": config,
			"active_configuration": nil, "logs": []any{}, "key_file": ProxyKeyPath(p.stateDir),
		}
	}
	status["configuration"] = config
	if status["enabled"] == false {
		status["port"] = config.Port
	}
	return status
}

// Annotate shows the values of a running listener and locks their edits.
func (p *ProxyController) Annotate(snapshot *protocol.SettingsSnapshot) {
	report, _ := p.report()
	active, _ := report["active_configuration"].(map[string]any)
	for i := range snapshot.Entries {
		entry := &snapshot.Entries[i]
		field, ok := strings.CutPrefix(entry.Key, "api_proxy.")
		if !ok {
			continue
		}
		if field == "enabled" {
			entry.Value = jsontext.Value(fmt.Sprint(p.Enabled()))
			continue
		}
		entry.Application = "next proxy enable"
		if active == nil {
			entry.Source = "saved configuration; proxy disabled"
			continue
		}
		value, err := protocol.Encode(active[field])
		if err != nil {
			continue
		}
		entry.Source = "active listener"
		if len(entry.Saved) > 0 && entry.Saved.Kind() != 'n' {
			if saved, err := protocol.Canonical(entry.Saved); err == nil && string(saved) != string(value) {
				entry.Source = "active listener; saved value differs"
			}
		}
		entry.Value = value
		restriction := proxyEditRestriction
		entry.Restriction = &restriction
	}
}

// Execute runs one proxy command and returns the status.
func (p *ProxyController) Execute(action protocol.ProxyAction) (any, error) {
	switch action.Action {
	case "status", "log":
	case "disable":
		// The mutex stays free while another process stops its listener.
		if err := StopShared(p.stateDir, proxyStopTimeout); err != nil {
			var timeout net.Error
			if errors.As(err, &timeout) && timeout.Timeout() {
				return nil, errors.New("API proxy stop timed out")
			}
			return nil, errors.New("API proxy could not stop")
		}
		p.Stop()
	case "enable":
		if err := p.enable(); err != nil {
			return nil, err
		}
	case "set":
		if p.Enabled() {
			return nil, errProxyEdits
		}
		if len(action.Changes) == 0 {
			return nil, errors.New("only API proxy settings can be changed")
		}
		for key := range action.Changes {
			if !slices.Contains(protocol.ProxyKeys, key) {
				return nil, errors.New("only API proxy settings can be changed")
			}
		}
		snapshot, err := p.app.SettingsSnapshot()
		if err != nil {
			return nil, err
		}
		update := protocol.SettingsUpdate{Revision: snapshot.Revision, Changes: action.Changes}
		if _, err := p.app.ApplySettings(update); err != nil {
			return nil, err
		}
	default:
		return nil, errors.New("unknown API proxy action")
	}
	status := p.status()
	if action.Action == "log" {
		status["view"] = "logs"
	}
	return status, nil
}

func (p *ProxyController) enable() error {
	if p.Enabled() {
		return nil
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	p.releaseLocked() // another process may have stopped the listener
	config := p.app.Config()
	if err := config.APIProxy.Validate(); err != nil {
		return err
	}
	lease, err := AcquireLease(p.stateDir)
	if err != nil {
		return err
	}
	owned := false
	defer func() {
		if !owned {
			lease.release()
		}
	}()
	provider, route, err := harness.ProxyRoute(config)
	if err != nil {
		return errors.New("proxy provider route is unavailable")
	}
	key, err := LoadProxyKey(p.stateDir)
	if err != nil {
		return errors.New("proxy key file is unavailable; check its owner-only permissions")
	}
	active := config.APIProxy
	active.ProviderModel = route
	reports, err := NewReports(p.stateDir, map[string]any{
		"enabled": true, "host": "127.0.0.1", "port": active.Port,
		"active_configuration": active, "key_file": ProxyKeyPath(p.stateDir), "logs": []any{},
	})
	if err != nil {
		return errors.New("proxy report could not be created")
	}
	handler := adapterHandler(active, func() (models.Provider, error) { return provider, nil })
	listener, err := startListenerLogged(active.Port, key, handler, LimitsFromConfig(active), &proxyLogging{reports, route})
	if err != nil {
		reports.Close()
		if errors.Is(err, syscall.EADDRINUSE) {
			return fmt.Errorf("API proxy port %d is in use", active.Port)
		}
		return errors.New("API proxy listener could not start")
	}
	owner, err := StartOwner(p.stateDir, lease, listener)
	if err != nil {
		reports.Close()
		return errors.New("proxy control socket could not start")
	}
	p.owner, p.reports, owned = owner, reports, true
	return nil
}

func (p *ProxyController) releaseLocked() {
	if p.owner != nil {
		p.owner.Stop()
		p.owner = nil
	}
	if p.reports != nil {
		p.reports.Close()
		p.reports = nil
	}
}

// Stop releases the listener owned by this server.
func (p *ProxyController) Stop() {
	if p == nil {
		return
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	p.releaseLocked()
}
