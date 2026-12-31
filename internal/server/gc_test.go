package server

import (
	"os"
	"runtime/debug"
	"slices"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

func gcPercent() int {
	value := debug.SetGCPercent(100)
	debug.SetGCPercent(value)
	return value
}

func startPercent(t *testing.T, value int) {
	t.Helper()
	previous := debug.SetGCPercent(value)
	t.Cleanup(func() {
		debug.SetGCPercent(previous)
		gcRaised.Store(false)
	})
}

func TestServerRaisesTheGCTargetForTheStart(t *testing.T) {
	startPercent(t, 100)
	t.Setenv("GOGC", "")
	SetGCTarget(false)
	if gcPercent() != startGCPercent {
		t.Fatal(gcPercent())
	}
	endStartGCTarget()
	if gcPercent() != sessionGCPercent {
		t.Fatal(gcPercent())
	}
	// A later turn changes nothing.
	debug.SetGCPercent(70)
	endStartGCTarget()
	if gcPercent() != 70 {
		t.Fatal(gcPercent())
	}
}

// E2: a resumed history keeps the default target.
func TestResumeKeepsTheDefaultGCTarget(t *testing.T) {
	startPercent(t, 100)
	t.Setenv("GOGC", "")
	SetGCTarget(true)
	if gcPercent() != 100 {
		t.Fatal(gcPercent())
	}
}

// E2: a long session goes back to the default when its first turn ends.
func TestFirstTurnEndsTheHigherGCTarget(t *testing.T) {
	startPercent(t, 100)
	t.Setenv("GOGC", "")
	SetGCTarget(false)
	_, input, output, _ := startTestServer(t, `[{"reply":{"text":"done"}}]`)
	result(t, call(t, input, output, "0", protocol.InitializeCommand{Version: 1}))
	if gcPercent() != startGCPercent {
		t.Fatal(gcPercent())
	}
	result(t, call(t, input, output, "1", protocol.PromptCommand{Text: "hi"}))
	nextEvent(t, output, "turn_finished")
	for deadline := time.Now().Add(5 * time.Second); gcPercent() != sessionGCPercent; time.Sleep(time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatal(gcPercent())
		}
	}
}

// E2: a session that is loaded before the first turn also gets the default.
func TestSessionSwitchEndsTheHigherGCTarget(t *testing.T) {
	startPercent(t, 100)
	t.Setenv("GOGC", "")
	SetGCTarget(false)
	server, _, _, _ := startTestServer(t, `[]`)
	id := server.app.SessionID()
	if err := server.moveSession(&id, nil); err != nil {
		t.Fatal(err)
	}
	if gcPercent() != sessionGCPercent {
		t.Fatal(gcPercent())
	}
}

// E1: the value of the user stays, also after a turn.
func TestUserGOGCStays(t *testing.T) {
	for value, percent := range map[string]int{"50": 50, "200": 200, "off": -1} {
		startPercent(t, percent)
		t.Setenv("GOGC", value)
		SetGCTarget(false)
		endStartGCTarget()
		if gcPercent() != percent {
			t.Fatal(value, gcPercent())
		}
	}
}

// E4: child processes get the same environment. E5: the memory limit of the
// user stays.
func TestGCTargetLeavesEnvironmentAndMemoryLimit(t *testing.T) {
	startPercent(t, 100)
	t.Setenv("GOGC", "")
	t.Setenv("GOMEMLIMIT", "1GiB")
	previous := debug.SetMemoryLimit(1 << 30)
	t.Cleanup(func() { debug.SetMemoryLimit(previous) })
	before := os.Environ()
	SetGCTarget(false)
	endStartGCTarget()
	if !slices.Equal(before, os.Environ()) || debug.SetMemoryLimit(-1) != 1<<30 {
		t.Fatal("the environment or the memory limit changed")
	}
}
