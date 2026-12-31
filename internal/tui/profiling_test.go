package tui

import (
	"encoding/json/jsontext"
	"strings"
	"testing"
	"time"

	"github.com/gdamore/tcell/v2"
)

func TestStartupRecordsAreSavedLoadedAndPruned(t *testing.T) {
	directory := t.TempDir() + "/state"
	for index := range profileLimit + 2 {
		s := newStartup(time.Now().Add(time.Duration(index)*time.Millisecond), directory)
		s.finish(startupReady, jsontext.Value(`[["Session open",5],["secret",9],["History load",7]]`))
		s.finish(startupFailed, nil)
	}
	profiles := loadProfiles(directory)
	if len(profiles) != profileLimit || len(profileRecords(directory)) != profileLimit {
		t.Fatal(len(profiles))
	}
	rows := strings.Join(profiles[0].details(time.Now()), "\n")
	if profiles[0].Outcome != startupReady || !strings.Contains(rows, "History load: 0.007 s *") || strings.Contains(rows, "secret") {
		t.Fatal(rows)
	}
}

func TestSlowStartupWarnsOnceAndProfilingOpensDetails(t *testing.T) {
	a, sender := readyApp(t)
	a.state.Ready = false
	a.startup = newStartup(time.Now().Add(-time.Minute), t.TempDir()+"/state")
	a.background()
	a.background()
	if len(a.state.Notes) != 1 || a.state.Notes[0] != slowStartupMessage {
		t.Fatal(a.state.Notes)
	}
	a.state.Ready = true
	a.background()
	a.enter("/profiling")
	if screen := a.text(); !strings.Contains(screen, "Ready after warning") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEnter, 0)
	if a.picker == nil || a.picker.title != "Startup timings" || !strings.Contains(a.text(), "Client launch:") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEnter, 0)
	if a.picker != nil || len(sender.commands) != 0 {
		t.Fatal(sender.commands)
	}
}
