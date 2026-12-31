package server

import "github.com/VBenevides/spore/internal/protocol"

// settingsSnapshot reads the settings and marks what the proxy owns.
func (s *Server) settingsSnapshot() (protocol.SettingsSnapshot, error) {
	snapshot, err := s.app.SettingsSnapshot()
	if err == nil && s.proxy != nil {
		s.proxy.Annotate(&snapshot)
	}
	return snapshot, err
}

// deferredSettingsReply names the saved values. The running operation keeps its
// own configuration until the next interaction.
func (s *Server) deferredSettingsReply(update protocol.SettingsUpdate) (map[string]any, error) {
	snapshot, err := s.settingsSnapshot()
	if err != nil {
		return nil, err
	}
	for i := range snapshot.Entries {
		entry := &snapshot.Entries[i]
		if value, ok := update.Changes[entry.Key]; ok && value.Kind() != 'n' {
			entry.Value, entry.Source = value, "saved user default"
		}
	}
	message := "Settings saved. They apply at the next interaction; the current turn is unchanged."
	queued := s.compaction != nil
	if queued {
		message = "Settings saved. They apply after compaction and the current interaction finish."
	}
	return map[string]any{
		"revision": snapshot.Revision, "entries": snapshot.Entries,
		"deferred": true, "queued": queued, "message": message,
	}, nil
}
