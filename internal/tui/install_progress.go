package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"slices"
)

// installStatus is what the server reported last about an installation.
type installStatus struct {
	Name  string `json:"name"`
	Stage string `json:"stage"`
	Done  int64  `json:"done"`
	Total int64  `json:"total"`
}

// line fits the step, a bar and the downloaded size into width cells.
func (s installStatus) line(width int) string {
	stage := firstOf(Sanitize(s.Stage), "Installing extension...")
	if s.Done <= 0 && s.Total <= 0 {
		return stage
	}
	megabytes := func(bytes int64) string { return fmt.Sprintf("%.1f MB", float64(bytes)/(1<<20)) }
	// Without a size there is no share of the whole to draw.
	if s.Total <= 0 {
		return stage + " " + megabytes(s.Done)
	}
	share := min(100, float64(s.Done)/float64(s.Total)*100)
	sizes := fmt.Sprintf("%3.0f%% %s / %s", share, megabytes(s.Done), megabytes(s.Total))
	cells := min(30, width-len(stage)-len(sizes)-len(" [] "))
	if cells < 5 {
		return stage + " " + sizes
	}
	return stage + " " + contextBar(share, cells) + " " + sizes
}

func (a *app) installNotification(raw jsontext.Value) {
	var status installStatus
	w := a.settings
	// A closed window, or a step of another installation, shows nothing.
	if w == nil || !w.saving || json.Unmarshal(raw, &status) != nil || status.Name != w.install.Name ||
		!slices.Contains(extensionKeys, "extensions."+status.Name) {
		return
	}
	w.install = status
}
