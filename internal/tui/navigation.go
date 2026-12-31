package tui

import "github.com/VBenevides/spore/internal/protocol"

// FavoriteToggle reports the Ctrl+S press that toggles a page favorite.
func FavoriteToggle(key Key) bool {
	return key.Kind == KeyPress && key.Mods == KeyModCtrl && key.Code == KeyChar && key.Rune == 's'
}

func detachedRead(session string, index uint) protocol.Command {
	return protocol.ReadInteractionCommand{
		Index:     &index,
		Direction: 0,
		Offset:    0,
		Tail:      true,
		Session:   &session,
	}
}

func navigationBackCommand(state *ClientState) protocol.Command {
	p := state.pager()
	if p.Session == nil {
		return protocol.ReadInteractionCommand{
			Index:     p.Index,
			Direction: -1,
			Offset:    0,
			Tail:      true,
		}
	}
	if target := p.PreviousDetachedTarget(); target != nil {
		return detachedRead(target.Session, target.Index)
	}
	return protocol.ReadInteractionCommand{
		Index:     p.OriginPage(),
		Direction: 0,
		Offset:    0,
		Tail:      true,
	}
}

func mainPageAfterOrigin(state *ClientState) protocol.Command {
	p := state.pager()
	if origin := p.OriginPage(); origin != nil && saturatingNext(*origin) < p.MainTotal {
		return protocol.ReadInteractionCommand{
			Index:     origin,
			Direction: 1,
			Offset:    0,
			Tail:      true,
		}
	}
	return protocol.ReadInteractionCommand{
		Direction: 0,
		Offset:    0,
		Tail:      true,
	}
}

func navigationForwardCommand(state *ClientState) protocol.Command {
	p := state.pager()
	if target := p.NextDetachedTarget(); target != nil {
		return detachedRead(target.Session, target.Index)
	}
	if p.Session != nil {
		return mainPageAfterOrigin(state)
	}
	return protocol.ReadInteractionCommand{
		Index:     p.Index,
		Direction: 1,
		Offset:    0,
		Tail:      true,
	}
}

// NavigationCommand maps chat-focus navigation keys to read-only commands.
// It returns false when the key does not request a page navigation.
func NavigationCommand(key Key, state *ClientState) (protocol.Command, bool) {
	if key.Mods != KeyModAlt && key.Mods != (KeyModAlt|KeyModCtrl) {
		return nil, false
	}
	if key.Code == KeyEnd && key.Mods == KeyModAlt {
		return protocol.ReadInteractionCommand{
			Direction: 0,
			Offset:    0,
			Tail:      true,
		}, true
	}
	direction := int8(0)
	switch {
	case key.Code == KeyLeft || key.IsChar('h'):
		direction = -1
	case key.Code == KeyRight || key.IsChar('l'):
		direction = 1
	default:
		return nil, false
	}
	if key.Ctrl() {
		session, ok := snapshotString(state.Snapshot["session"])
		if !ok {
			return nil, false
		}
		return protocol.ReadFavoriteCommand{
			Session:   session,
			PromptID:  state.pager().PromptID,
			Direction: direction,
		}, true
	}
	if direction < 0 {
		return navigationBackCommand(state), true
	}
	return navigationForwardCommand(state), true
}
