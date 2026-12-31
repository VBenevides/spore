// What a composer prompt must pass before its turn starts.

package harness

import (
	"errors"

	"github.com/VBenevides/spore/internal/models"
)

// AdmitPrompt loads the attachments of the next prompt through the read policy
// and checks that the user message fits the journal. A refusal leaves no
// pending image, so the client keeps its draft. The notice reports old job
// completions that stayed pending.
func (a *Application) AdmitPrompt(text string, attachments []string) (notice string, err error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.pendingImages = nil
	if a.jobs != nil {
		if _, err := a.jobs.RetireStale(a.sessionID, ""); err != nil {
			notice = "Old job completions were not retired: " + err.Error()
		}
	}
	images, err := a.loadPromptImages(attachments)
	if err != nil {
		return notice, err
	}
	user := models.UserMessage(text)
	user.Images = images
	record := mustJSON(map[string]any{"type": "message", "at": models.Now(), "message": user})
	if err := a.session.CheckAppend(record); err != nil {
		return notice, err
	}
	a.pendingImages = images
	return notice, nil
}

func (a *Application) loadPromptImages(paths []string) ([]models.ImagePart, error) {
	if len(paths) > models.MaxImagesPerMessage {
		return nil, errors.New("too many attachments for one message")
	}
	var parts []models.ImagePart
	total := 0
	seen := map[string]bool{}
	for _, path := range paths {
		if seen[path] {
			continue
		}
		seen[path] = true
		part, err := a.attachments.Load(&a.config, a.sessionID, path)
		if err != nil {
			return nil, err
		}
		data, err := part.Bytes()
		if err != nil {
			return nil, err
		}
		if total += len(data); total > models.MaxTotalImageBytes {
			return nil, errors.New("attachments exceed the total size limit")
		}
		parts = append(parts, part)
	}
	return parts, nil
}
