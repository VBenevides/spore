package harness

// The first request of a resumed session measures every message and takes the
// digest of every tool result. Both are kept by content, so a background pass
// after the resume does this work before the user sends. The pass changes no
// message and no pruning state, so the request stays the same.

import (
	"context"
	"slices"

	"github.com/VBenevides/spore/internal/models"
)

type warmup struct {
	cancel context.CancelFunc
	done   chan struct{}
}

func startWarmup(history []models.Message) warmup {
	if len(history) == 0 {
		return warmup{}
	}
	ctx, cancel := context.WithCancel(context.Background())
	w := warmup{cancel, make(chan struct{})}
	history = slices.Clone(history) // the owner replaces elements
	go func() {
		defer close(w.done)
		// The request does this work itself, and reports what fails.
		defer func() { _ = recover() }()
		for _, message := range history {
			if ctx.Err() != nil {
				return
			}
			message.Measure()
			if message.Role == "tool" {
				evidenceDigest(message.Text)
			}
		}
	}()
	return w
}

// stop ends the pass and waits for it.
func (w warmup) stop() {
	if w.done != nil {
		w.cancel()
		<-w.done
	}
}
