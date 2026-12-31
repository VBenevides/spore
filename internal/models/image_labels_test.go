package models

import (
	"fmt"
	"strings"
	"testing"
)

func TestImageLabelsKeepOrderOnSupportedRoutes(t *testing.T) {
	for _, kind := range []Kind{OpenAI, Anthropic, Claude, Codex, CommandCode, CommandCodeSub} {
		for _, count := range []int{0, 1, 8, 9} {
			t.Run(fmt.Sprintf("%s/%d", kind, count), func(t *testing.T) {
				endpoint := ""
				if kind == CommandCode || kind == CommandCodeSub {
					endpoint = "http://127.0.0.1:1/v1/generate"
				}
				provider := routeProvider(t, kind, "fixture", endpoint)
				images := []ImagePart{}
				for index := range count {
					source := fmt.Sprintf("folder%d/shot.png", index)
					if index == 2 {
						source = "spore-session://Session01/clipboard.png"
					}
					image, err := NewImagePart("image/png", imageBytes["image/png"], &source)
					must(t, err)
					images = append(images, image)
				}
				request := Request{System: "fixture", MaxOutputTokens: 64, Messages: []Message{{Role: "user", Text: "look", Images: images}}}
				if count == 9 {
					if _, err := provider.Payload(request); err == nil {
						t.Fatal("ninth image accepted")
					}
					return
				}
				sent := body(t, provider, request)
				var content []any
				switch kind {
				case Anthropic, Claude:
					content, _ = at(sent, "messages", 0, "content").([]any)
				case Codex:
					content, _ = at(sent, "input", 0, "content").([]any)
				case CommandCode, CommandCodeSub:
					content, _ = at(sent, "params", "messages", 0, "content").([]any)
				default:
					content, _ = at(sent, "messages", 1, "content").([]any)
				}
				if count == 0 {
					if len(content) > 1 {
						t.Fatal("zero images gained labels", content)
					}
					return
				}
				if len(content) != 1+2*count {
					t.Fatal("image or label lost", len(content))
				}
				for index, image := range images {
					position := 1 + index*2
					if kind == Anthropic || kind == Claude {
						position = index * 2
					}
					label := content[position].(map[string]any)["text"]
					if label != imageSourceText(image, index) || len(label.(string)) > 600 {
						t.Fatal("wrong or unbounded label", label)
					}
					imagePart := content[position+1].(map[string]any)
					switch kind {
					case Anthropic, Claude:
						if imagePart["source"].(map[string]any)["data"] != image.Data {
							t.Fatal("image bytes changed")
						}
					case CommandCode, CommandCodeSub:
						if imagePart["image"] != dataURL(image) {
							t.Fatal("image bytes changed")
						}
					case Codex:
						if imagePart["image_url"] != dataURL(image) {
							t.Fatal("image bytes changed")
						}
					default:
						if imagePart["image_url"].(map[string]any)["url"] != dataURL(image) {
							t.Fatal("image bytes changed")
						}
					}
				}
			})
		}
	}
}

func TestImageSourceLabelsRejectUnsafeInput(t *testing.T) {
	for _, source := range []string{"", "/host/image.png", `C:/host/image.png`, `dir\image.png`, "../image.png", "dir/../image.png", "dir/./image.png", "dir//image.png", "image\n.png", "image\x00.png", "image\x1b.png", "image\u202e.png", "\xff.png", " image.png", strings.Repeat("x", 257), "https://example.com/image.png", "spore-session://s/../a.png", "spore-session://s/a/b.png", "spore-session://s/.hidden.png", "spore-session://s/a.gif", "spore-session:///a.png"} {
		if _, err := NewImagePart("image/png", imageBytes["image/png"], &source); err == nil {
			t.Errorf("unsafe source accepted: %q", source)
		}
	}
	for _, source := range []string{"left/shot.png", "right/shot.png", "日本語.png", `folder/"quoted".png`, "spore-session://Session01/a.b.png", strings.Repeat("x", 252) + ".png"} {
		image, err := NewImagePart("image/png", imageBytes["image/png"], &source)
		must(t, err)
		label := imageSourceText(image, 0)
		if !strings.Contains(label, "untrusted") || len(label) > 600 {
			t.Fatal("unsafe label", label)
		}
	}
	image, err := NewImagePart("image/png", imageBytes["image/png"], nil)
	must(t, err)
	if imageSourceText(image, 0) != `Image 1 source (untrusted): "unlabeled attachment"` {
		t.Fatal("unlabeled image acquired a false path")
	}
}
