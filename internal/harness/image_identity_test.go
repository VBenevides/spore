package harness

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func TestAttachmentIdentitySurvivesLoadAndPruning(t *testing.T) {
	config := promptFixture(t)
	png := []byte("\x89PNG\r\n\x1a\nfixture")
	for _, dir := range []string{"left", "right"} {
		must(t, os.MkdirAll(filepath.Join(config.Workspace, dir), 0o700))
		must(t, os.WriteFile(filepath.Join(config.Workspace, dir, "shot.png"), png, 0o600))
		image, err := LoadAttachment(&config, "Session01", dir+"/shot.png")
		must(t, err)
		if image.Source == nil || *image.Source != dir+"/shot.png" {
			t.Fatal("workspace identity lost")
		}
	}
	outside := filepath.Join(t.TempDir(), "outside.png")
	must(t, os.WriteFile(outside, png, 0o600))
	must(t, os.Symlink(outside, filepath.Join(config.Workspace, "link.png")))
	if _, err := LoadAttachment(&config, "Session01", "link.png"); err == nil {
		t.Fatal("symlink escape accepted")
	}
	images := filepath.Join(config.SessionsDir(), "Session01", "images")
	must(t, os.MkdirAll(images, 0o700))
	path := filepath.Join(images, "clipboard.png")
	must(t, os.WriteFile(path, png, 0o600))
	source := SessionImagePrefix + "Session01/clipboard.png"
	part, err := LoadAttachment(&config, "Session01", source)
	must(t, err)
	if part.Source == nil || *part.Source != source {
		t.Fatal("clipboard identity changed")
	}
	cache := &imageCache{parts: map[string]cachedImage{}}
	messages := []models.Message{{Role: "user", Text: "[Image 1]", Images: []models.ImagePart{{MediaType: "image/png", Source: &source}}}}
	rehydrateImages(messages, images, "Session01", cache)
	if len(messages[0].Images) != 1 || *messages[0].Images[0].Source != source {
		t.Fatal("resume lost image identity")
	}
	must(t, os.Remove(path))
	messages[0].Images = []models.ImagePart{{MediaType: "image/png", Source: &source}}
	rehydrateImages(messages, images, "Session01", cache)
	if len(messages[0].Images) != 0 || messages[0].Text != "[Image 1]" {
		t.Fatal("missing image retained a false payload or changed prompt text")
	}
}
