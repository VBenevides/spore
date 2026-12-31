package server

import (
	"bytes"
	"encoding/json/v2"

	"github.com/VBenevides/spore/internal/harness/secrets"
)

// outFrame is one queued line. A history reply only shows stored text, so it
// does not need a new secret scan.
type outFrame struct {
	data    []byte
	history bool
}

// redactor masks secrets in every frame before it leaves the server.
type redactor struct {
	filter   *secrets.Filter
	admitted bool
}

// display scans again for replies and for events that carry new command output.
// Streaming events use the values known at request admission.
func (r *redactor) display(frame outFrame) ([]byte, error) {
	if r.filter == nil {
		return frame.data, nil
	}
	refresh := !r.admitted
	if !refresh && !frame.history {
		var header struct {
			Params struct {
				Event string `json:"event"`
			} `json:"params"`
		}
		if err := json.Unmarshal(frame.data, &header); err != nil {
			return nil, err
		}
		switch header.Params.Event {
		case "", "tool_finished", "exec_finished", "job_completed", "jobs_state", "turn_finished":
			refresh = true
		}
	}
	var snapshot secrets.Snapshot
	if refresh {
		snapshot = r.filter.Refreshed()
	} else {
		snapshot = r.filter.Cached()
	}
	shown, err := snapshot.Display(bytes.TrimSuffix(frame.data, []byte("\n")))
	if err != nil {
		return nil, err
	}
	r.admitted = true
	return append(bytes.Clone(shown), '\n'), nil
}
