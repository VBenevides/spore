package tui

import (
	"encoding/json/jsontext"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestFavoriteToggleRequiresExactCtrlSPress(t *testing.T) {
	if !FavoriteToggle(CharKey('s', KeyModCtrl)) {
		t.Fatal("Ctrl+S not recognized")
	}
	release := CharKey('s', KeyModCtrl)
	release.Kind = KeyRelease
	if FavoriteToggle(release) || FavoriteToggle(CharKey('s', 0)) || FavoriteToggle(CharKey('s', KeyModCtrl|KeyModAlt)) || FavoriteToggle(CharKey('S', KeyModCtrl)) {
		t.Fatal("inexact key accepted")
	}
}

func TestNavigationMainHistoryAndDetachedInterleaving(t *testing.T) {
	var s ClientState
	index := uint(2)
	s.Pages = NewPager()
	s.Pages.Index = &index
	cmd, ok := NavigationCommand(NamedKey(KeyLeft, KeyModAlt), &s)
	back, isBack := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isBack || back.Index == nil || *back.Index != 2 || back.Direction != -1 || !back.Tail || back.Session != nil {
		t.Fatal("history back", cmd, ok)
	}
	cmd, ok = NavigationCommand(CharKey('l', KeyModAlt), &s)
	forward, isForward := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isForward || forward.Index == nil || *forward.Index != 2 || forward.Direction != 1 || forward.Session != nil {
		t.Fatal("history forward", cmd, ok)
	}
	cmd, ok = NavigationCommand(NamedKey(KeyEnd, KeyModAlt), &s)
	latest, isLatest := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isLatest || latest.Index != nil || latest.Direction != 0 || latest.Session != nil || !latest.Tail {
		t.Fatal("latest command", cmd, ok)
	}
	for _, key := range []Key{NamedKey(KeyLeft, KeyModShift), NamedKey(KeyUp, KeyModAlt), CharKey('h', KeyModCtrl), NamedKey(KeyLeft, KeyModAlt|KeyModShift)} {
		if _, ok := NavigationCommand(key, &s); ok {
			t.Fatal("unexpected navigation", key)
		}
	}

	// Detached pages are interleaved after their origin page, not appended.
	s.Pages = NewPager()
	s.Pages.MainTotal = 2
	s.Pages.DetachedPages = []DetachedPage{
		{Session: "side-a", Index: uintPointer(0), Total: 1, Origin: 0, OriginTotal: 2, Ordinal: 1},
		{Session: "side-b", Index: uintPointer(1), Total: 2, Origin: 0, OriginTotal: 2, Ordinal: 2},
		{Session: "side-c", Index: uintPointer(0), Total: 1, Origin: 1, OriginTotal: 2, Ordinal: 1},
	}
	s.Pages.Session = ptrString("side-a")
	s.Pages.ViewDetached = ptrString("side-a")
	s.Pages.Index = uintPointer(0)
	cmd, ok = NavigationCommand(CharKey('l', KeyModAlt), &s)
	next, isRead := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isRead || next.Session == nil || *next.Session != "side-b" || next.Index == nil || *next.Index != 1 || next.Direction != 0 {
		t.Fatal("next detached", cmd, ok)
	}
	s.Pages.Session = ptrString("side-b")
	s.Pages.ViewDetached = ptrString("side-b")
	s.Pages.Index = uintPointer(1)
	cmd, ok = NavigationCommand(CharKey('h', KeyModAlt), &s)
	prev, isRead := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isRead || prev.Session == nil || *prev.Session != "side-a" || prev.Index == nil || *prev.Index != 0 {
		t.Fatal("previous detached", cmd, ok)
	}
	// Forward from the last detached page at an origin returns its next main page.
	cmd, ok = NavigationCommand(NamedKey(KeyRight, KeyModAlt), &s)
	nextMain, isRead := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isRead || nextMain.Session != nil || nextMain.Index == nil || *nextMain.Index != 0 || nextMain.Direction != 1 {
		t.Fatal("main after origin", cmd, ok)
	}
	// Back from the first detached page returns the origin main page.
	s.Pages.Session = ptrString("side-a")
	s.Pages.ViewDetached = ptrString("side-a")
	cmd, ok = NavigationCommand(NamedKey(KeyLeft, KeyModAlt), &s)
	origin, isRead := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isRead || origin.Session != nil || origin.Index == nil || *origin.Index != 0 || origin.Direction != 0 {
		t.Fatal("origin page", cmd, ok)
	}
	// At the last main page the origin fallthrough requests the newest page.
	s.Pages = NewPager()
	s.Pages.MainTotal = 1
	s.Pages.DetachedPages = []DetachedPage{{Session: "side-tail", Index: uintPointer(0), Total: 1, Origin: 0, OriginTotal: 1, Ordinal: 1}}
	s.Pages.Session = ptrString("side-tail")
	s.Pages.ViewDetached = ptrString("side-tail")
	cmd, ok = NavigationCommand(NamedKey(KeyRight, KeyModAlt), &s)
	tail, isRead := cmd.(protocol.ReadInteractionCommand)
	if !ok || !isRead || tail.Index != nil || tail.Direction != 0 || !tail.Tail {
		t.Fatal("tail fallthrough", cmd, ok)
	}

	// Ctrl+Alt navigation reads the favorite list for the current session.
	s.Snapshot = map[string]jsontext.Value{"session": jsontext.Value(`"sess-main"`)}
	s.Pages = NewPager()
	prompt := uint64(9)
	s.Pages.PromptID = &prompt
	cmd, ok = NavigationCommand(CharKey('h', KeyModAlt|KeyModCtrl), &s)
	favorite, isFavorite := cmd.(protocol.ReadFavoriteCommand)
	if !ok || !isFavorite || favorite.Session != "sess-main" || favorite.PromptID == nil || *favorite.PromptID != 9 || favorite.Direction != -1 {
		t.Fatal("favorite command", cmd, ok)
	}
	delete(s.Snapshot, "session")
	if _, ok := NavigationCommand(CharKey('l', KeyModAlt|KeyModCtrl), &s); ok {
		t.Fatal("favorite without session")
	}
}
