package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"

	"github.com/VBenevides/spore/internal/protocol"
)

// ClientProtocol holds the common, UI-independent part of client state.
// Snapshot stays raw JSON: the client neither loads credentials nor rewrites
// unknown server metadata, and large integer identities retain exact values.
type ClientProtocol struct {
	Ready        bool
	Reinitialize bool
	Capabilities map[string]bool
	Snapshot     map[string]jsontext.Value
	sequence     uint64
}

func (s *ClientProtocol) Supports(capability string) bool { return s.Capabilities[capability] }
func (s *ClientProtocol) AcceptResult(raw jsontext.Value) error {
	var result map[string]jsontext.Value
	if json.Unmarshal(raw, &result) != nil {
		return nil
	}
	if snapshot, ok := result["state"]; ok {
		if !s.Ready {
			var version uint64
			if result["version"].Kind() != '0' || json.Unmarshal(result["version"], &version) != nil {
				return errors.New("server did not report a protocol version")
			}
			if version != protocol.Version {
				return fmt.Errorf("server speaks protocol version %d; this client supports %d", version, protocol.Version)
			}
			s.Capabilities = map[string]bool{}
			var capabilities []jsontext.Value
			if json.Unmarshal(result["capabilities"], &capabilities) == nil {
				for _, item := range capabilities {
					var name string
					if item.Kind() == '"' && json.Unmarshal(item, &name) == nil {
						s.Capabilities[name] = true
					}
				}
			}
		}
		if e := s.acceptSnapshot(snapshot); e != nil {
			return e
		}
		s.Ready = true
	} else if _, ok := result["session"]; ok && result["accepted"] == nil {
		return s.acceptSnapshot(raw)
	}
	return nil
}
func (s *ClientProtocol) acceptSnapshot(raw jsontext.Value) error {
	var snapshot map[string]jsontext.Value
	if raw.Kind() != '{' || json.Unmarshal(raw, &snapshot) != nil {
		return errors.New("invalid server state snapshot")
	}
	s.Snapshot = snapshot
	return nil
}

// AcceptEvent returns false for already seen events. A replacement process
// restarts its sequence at one; Restarting deliberately forgets the old counter.
func (s *ClientProtocol) AcceptEvent(event protocol.Event) (bool, error) {
	if event.Sequence <= s.sequence {
		return false, nil
	}
	if s.sequence == ^uint64(0) || event.Sequence != s.sequence+1 {
		return false, errors.New("server event sequence gap; reconnect and obtain state")
	}
	s.sequence = event.Sequence
	switch kind := event.Kind.(type) {
	case protocol.RestartingEvent:
		s.sequence = 0
		s.Ready = false
	case protocol.RestartedEvent:
		s.Reinitialize = true
	case protocol.StateEvent:
		raw, e := json.Marshal(kind.Snapshot)
		if e != nil {
			return false, e
		}
		if e = s.acceptSnapshot(raw); e != nil {
			return false, e
		}
	}
	return true, nil
}
