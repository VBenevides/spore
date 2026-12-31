package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

// Startup timing history. Records contain only times and fixed labels.
const (
	profileLimit       = 20
	profileByteLimit   = 8192
	startupWarning     = 10 * time.Second
	profileDirectory   = "startup-profiles"
	startupReady       = "Ready"
	startupFailed      = "Failed"
	startupCancelled   = "Cancelled"
	slowStartupMessage = "Session is taking too long to initialize"
)

var serverSteps = []string{
	"Server configuration", "Initial state preparation", "Initial backend attempt and fallback",
	"State and guard preparation", "Model route selection", "Session open", "Execution environment",
	"Provider setup", "History load", "Tools and modules", "Workspace context", "Initial server snapshot",
}

// profileStep is one server phase. The file stores it as a pair.
type profileStep struct {
	Name string
	MS   uint64
}

func (s profileStep) MarshalJSON() ([]byte, error) { return json.Marshal([]any{s.Name, s.MS}) }

func (s *profileStep) UnmarshalJSON(data []byte) error {
	var pair []jsontext.Value
	if err := json.Unmarshal(data, &pair); err != nil {
		return err
	}
	if len(pair) != 2 {
		return errors.New("a startup step is a pair")
	}
	if err := json.Unmarshal(pair[0], &s.Name); err != nil {
		return err
	}
	return json.Unmarshal(pair[1], &s.MS)
}

type startupProfile struct {
	StartedMS   uint64        `json:"started_ms"`
	ElapsedMS   uint64        `json:"elapsed_ms"`
	WarningMS   *uint64       `json:"warning_ms"`
	Outcome     string        `json:"outcome"`
	LaunchMS    *uint64       `json:"launch_ms"`
	WaitMS      *uint64       `json:"wait_ms"`
	ServerSteps []profileStep `json:"server_steps"`
}

func stepSeconds(ms uint64) string { return fmt.Sprintf("%.3f s", float64(ms)/1000) }

func (p startupProfile) label(now time.Time) string {
	age := (uint64(now.UnixMilli()) - min(uint64(now.UnixMilli()), p.StartedMS)) / 1000
	when := fmt.Sprintf("%ds ago", age)
	switch {
	case age >= 86400:
		when = fmt.Sprintf("%dd ago", age/86400)
	case age >= 3600:
		when = fmt.Sprintf("%dh ago", age/3600)
	case age >= 60:
		when = fmt.Sprintf("%dm ago", age/60)
	}
	outcome := p.Outcome
	if outcome == startupReady && p.WarningMS != nil {
		outcome = "Ready after warning"
	}
	return when + " | " + stepSeconds(p.ElapsedMS) + " | " + outcome
}

func (p startupProfile) details(now time.Time) []string {
	rows := []string{p.label(now)}
	for _, row := range []struct {
		prefix string
		ms     *uint64
	}{{"Warning at +", p.WarningMS}, {"Client launch: ", p.LaunchMS}, {"Client initialize wait: ", p.WaitMS}} {
		if row.ms != nil {
			rows = append(rows, row.prefix+stepSeconds(*row.ms))
		}
	}
	rows = append(rows, "Server steps (overlap client wait):")
	var slowest profileStep
	for _, step := range p.ServerSteps {
		if step.MS >= slowest.MS {
			slowest = step
		}
	}
	for _, step := range p.ServerSteps {
		if !slices.Contains(serverSteps, step.Name) {
			continue
		}
		marker := ""
		if step.Name == slowest.Name {
			marker = " *"
		}
		rows = append(rows, step.Name+": "+stepSeconds(step.MS)+marker)
	}
	if len(p.ServerSteps) == 0 {
		rows = append(rows, "No server timings received")
	}
	return rows
}

// startup measures one client start. It saves one record.
type startup struct {
	start     time.Time
	requested time.Time
	launch    *uint64
	warning   *uint64
	directory string
	latest    *startupProfile
}

func newStartup(start time.Time, directory string) *startup {
	now := time.Now()
	launch := uint64(now.Sub(start).Milliseconds())
	return &startup{start: start, requested: now, launch: &launch, directory: directory}
}

// warn reports once that the start takes too long.
func (s *startup) warn(now time.Time) bool {
	if s.latest != nil || s.warning != nil || now.Sub(s.start) < startupWarning {
		return false
	}
	ms := uint64(now.Sub(s.start).Milliseconds())
	s.warning = &ms
	return true
}

// finish saves the first outcome. A failed save is not reported.
func (s *startup) finish(outcome string, steps jsontext.Value) {
	if s.latest != nil {
		return
	}
	wait := uint64(time.Since(s.requested).Milliseconds())
	profile := startupProfile{
		StartedMS: uint64(s.start.UnixMilli()), ElapsedMS: uint64(time.Since(s.start).Milliseconds()),
		WarningMS: s.warning, Outcome: outcome, LaunchMS: s.launch, WaitMS: &wait, ServerSteps: []profileStep{},
	}
	items, _ := snapshotArray(steps)
	for _, raw := range items[:min(len(items), len(serverSteps))] {
		var step profileStep
		if json.Unmarshal(raw, &step) == nil && slices.Contains(serverSteps, step.Name) {
			profile.ServerSteps = append(profile.ServerSteps, step)
		}
	}
	s.latest = &profile
	_ = saveProfile(s.directory, profile)
}

// profileRecords lists the record files, newest first.
func profileRecords(state string) []string {
	directory := filepath.Join(state, profileDirectory)
	if info, err := os.Lstat(directory); err != nil || !info.IsDir() {
		return nil
	}
	entries, _ := os.ReadDir(directory)
	var paths []string
	for _, entry := range entries {
		if strings.HasPrefix(entry.Name(), "startup-") && entry.Type().IsRegular() {
			paths = append(paths, filepath.Join(directory, entry.Name()))
		}
	}
	slices.Sort(paths)
	slices.Reverse(paths)
	return paths
}

func loadProfiles(state string) []startupProfile {
	var profiles []startupProfile
	if state == "" {
		return nil
	}
	for _, path := range profileRecords(state) {
		file, err := os.Open(path)
		if err != nil {
			continue
		}
		data, err := io.ReadAll(io.LimitReader(file, profileByteLimit))
		closeQuietly(file)
		var profile startupProfile
		if err != nil || json.Unmarshal(data, &profile) != nil {
			continue
		}
		if profiles = append(profiles, profile); len(profiles) == profileLimit {
			break
		}
	}
	return profiles
}

func saveProfile(state string, profile startupProfile) error {
	if state == "" {
		return nil
	}
	data, err := json.Marshal(profile)
	if err != nil {
		return err
	}
	name := fmt.Sprintf("startup-%020d-%d-%d", profile.StartedMS, os.Getpid(), time.Now().UnixNano())
	if err := WritePrivateAtomic(filepath.Join(state, profileDirectory, name), data); err != nil {
		return err
	}
	records := profileRecords(state)
	for _, old := range records[min(len(records), profileLimit):] {
		_ = os.Remove(old)
	}
	return nil
}

// profileMenu lists the newest records. Enter shows the timings of one.
func (a *app) profileMenu() *picker {
	var profiles []startupProfile
	if a.startup != nil {
		profiles = loadProfiles(a.startup.directory)
		if latest := a.startup.latest; latest != nil {
			profiles = slices.DeleteFunc(profiles, func(p startupProfile) bool { return p.StartedMS == latest.StartedMS })
			profiles = append([]startupProfile{*latest}, profiles...)
		}
	}
	menu := &picker{kind: pickerProfiling, title: "Startup profiling"}
	now := time.Now()
	for _, profile := range profiles[:min(len(profiles), profileLimit)] {
		rows := profile.details(now)
		menu.items = append(menu.items, pickerChoice{label: profile.label(now), detail: strings.Join(rows, "\n"), open: func() {
			details := &picker{kind: pickerProfiling, title: "Startup timings"}
			for _, row := range rows {
				details.items = append(details.items, pickerChoice{label: row})
			}
			a.picker = details
		}})
	}
	return menu
}
