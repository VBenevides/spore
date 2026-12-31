package tui

import "fmt"

const QuitPressCount = 3
const QuitWindowMS uint64 = 1500
const CancelWindowMS uint64 = 2000

type QuitAction struct {
	Quit               bool
	Presses, Remaining uint8
}

func (a QuitAction) Note() string {
	if a.Quit {
		return ""
	}
	return fmt.Sprintf("Ctrl+C %d/%d · press %d more to quit", a.Presses, QuitPressCount, a.Remaining)
}

// QuitGuard must be reset for other keys, a busy turn or non-empty input.
// Milliseconds come from a monotonic source supplied by the event loop.
type QuitGuard struct {
	presses uint8
	last    uint64
	seen    bool
}

func (g *QuitGuard) Press(now uint64) QuitAction {
	if g.seen && now > g.last && now-g.last > QuitWindowMS {
		g.presses = 0
	}
	if g.presses < 255 {
		g.presses++
	}
	g.last = now
	g.seen = true
	if g.presses >= QuitPressCount {
		g.Reset()
		return QuitAction{Quit: true}
	}
	return QuitAction{Presses: g.presses, Remaining: QuitPressCount - g.presses}
}
func (g *QuitGuard) Reset()         { *g = QuitGuard{} }
func (g *QuitGuard) Presses() uint8 { return g.presses }

// CancelGuard requires two Esc presses for the same optional turn identity.
// An absent identity is deliberately different from an explicitly empty id.
type CancelGuard struct {
	armed   bool
	at      uint64
	turn    string
	hasTurn bool
}

func (g *CancelGuard) Press(now uint64, turn *string) bool {
	id := ""
	if turn != nil {
		id = *turn
	}
	elapsed := uint64(0)
	if now > g.at {
		elapsed = now - g.at
	}
	if g.armed && elapsed <= CancelWindowMS && g.hasTurn == (turn != nil) && g.turn == id {
		g.Reset()
		return true
	}
	*g = CancelGuard{armed: true, at: now, turn: id, hasTurn: turn != nil}
	return false
}
func (g *CancelGuard) Reset() { *g = CancelGuard{} }
