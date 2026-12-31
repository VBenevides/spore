package models

import (
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json/v2"
	"strings"
	"testing"
)

var imageBytes = map[string][]byte{
	"image/png":  {0x89, 'P', 'N', 'G', 13, 10, 26, 10, 0, 1},
	"image/jpeg": {0xff, 0xd8, 0xff, 0xe0, 0},
	"image/webp": []byte("RIFF\x00\x00\x00\x00WEBPVP8 "),
}

func part(t *testing.T, mediaType string) ImagePart {
	t.Helper()
	source := "shot.png"
	image, err := NewImagePart(mediaType, imageBytes[mediaType], &source)
	must(t, err)
	return image
}

func look(images ...ImagePart) Request {
	request := Request{System: "system", MaxOutputTokens: 64,
		Tools: []ToolDefinition{{Name: "read", Description: "read", Parameters: []byte(`{"type":"object"}`)}}}
	for _, image := range images {
		request.Messages = append(request.Messages, Message{Role: "user", Text: "look", Images: []ImagePart{image}})
	}
	return request
}

func TestImagePartsAreValidated(t *testing.T) {
	png, jpeg := imageBytes["image/png"], imageBytes["image/jpeg"]
	for _, test := range []struct {
		mediaType string
		data      []byte
	}{{"image/gif", png}, {"image/png", jpeg}, {"image/jpeg", png}, {"image/webp", png}, {"image/png", png[:3]},
		{"image/png", make([]byte, MaxImageBytes+1)}} {
		if _, err := NewImagePart(test.mediaType, test.data, nil); err == nil {
			t.Error(test.mediaType, len(test.data))
		}
	}
	tampered, absolute, labelled := part(t, "image/png"), part(t, "image/png"), part(t, "image/jpeg")
	tampered.Data += "!!!not-base64"
	path := "/etc/passwd"
	absolute.Source = &path
	if tampered.Validate() == nil || absolute.Validate() == nil {
		t.Error("an invalid part was accepted")
	}
	data, err := labelled.Bytes()
	if err != nil || string(data) != string(jpeg) || *labelled.Source != "shot.png" || len(labelled.Digest()) != 64 {
		t.Error(labelled, err)
	}
}

func TestImageLengthsAndDigests(t *testing.T) {
	message, total := UserMessage("images"), 0
	for _, mediaType := range []string{"image/png", "image/jpeg", "image/webp"} {
		image := part(t, mediaType)
		sum := sha256.Sum256([]byte(image.MediaType + ":" + image.Data))
		if image.Digest() != hex.EncodeToString(sum[:]) {
			t.Error(mediaType, image.Digest())
		}
		total += len(imageBytes[mediaType])
		message.Images = append(message.Images, image)
	}
	if size, err := message.ImagesBytes(); err != nil || size != total {
		t.Error(size, total, err)
	}
	message.Images[0].Data += "!"
	if _, err := message.ImagesBytes(); err == nil {
		t.Error("a changed image was accepted")
	}
}

func TestDecodedImagesKeepTheByteLimit(t *testing.T) {
	for _, size := range []int{MaxImageBytes, MaxImageBytes + 1} {
		data := make([]byte, size)
		copy(data, imageBytes["image/png"])
		var image ImagePart
		must(t, json.Unmarshal([]byte(`{"media_type":"image/png","data":"`+base64.StdEncoding.EncodeToString(data)+`","source":null}`), &image))
		message := UserMessage("look")
		message.Images = []ImagePart{image}
		_, err := message.ImagesBytes()
		if fits := size <= MaxImageBytes; (image.Validate() == nil) != fits || (err == nil) != fits {
			t.Error(size, err)
		}
	}
}

func TestImageCountAndTotalLimits(t *testing.T) {
	model := ModelInfo{ContextTokens: 100_000, OutputTokens: 1000}
	images := []ImagePart{}
	for range MaxImagesPerMessage {
		images = append(images, part(t, "image/png"))
	}
	if err := look(images...).CheckBudget(model); err != nil {
		t.Error(err)
	}
	crowded := look(images[0])
	crowded.Messages[0].Images = append(crowded.Messages[0].Images, images...)
	if crowded.CheckImages() == nil || MaxTotalImageBytes != MaxImageBytes*4 {
		t.Error("the limits")
	}
}

func TestImagesPerRoute(t *testing.T) {
	chat := routeProvider(t, OpenAI, "gpt", "")
	sent := body(t, chat, look(part(t, "image/png")))
	expect(t, sent, "system", "messages", 0, "content")
	expect(t, sent, "text", "messages", 1, "content", 0, "type")
	expect(t, sent, "look", "messages", 1, "content", 0, "text")
	expect(t, sent, `Image 1 source (untrusted): "shot.png"`, "messages", 1, "content", 1, "text")
	expect(t, sent, "image_url", "messages", 1, "content", 2, "type")
	isData := func(value any) {
		t.Helper()
		if url, _ := value.(string); !strings.HasPrefix(url, "data:image/png;base64,") {
			t.Error(value)
		}
	}
	isData(at(sent, "messages", 1, "content", 2, "image_url", "url"))

	sent = body(t, routeProvider(t, Anthropic, "claude", ""), look(part(t, "image/jpeg")))
	expect(t, sent, `Image 1 source (untrusted): "shot.png"`, "messages", 0, "content", 0, "text")
	expect(t, sent, "image", "messages", 0, "content", 1, "type")
	expect(t, sent, "base64", "messages", 0, "content", 1, "source", "type")
	expect(t, sent, "image/jpeg", "messages", 0, "content", 1, "source", "media_type")
	expect(t, sent, "text", "messages", 0, "content", 2, "type")

	responses := routeProvider(t, OpenAI, "gpt", "https://api.openai.com/v1/responses")
	if _, err := responses.Payload(look(part(t, "image/png"))); responses.SupportsImages() || err == nil ||
		!strings.Contains(err.Error(), "does not accept image input") {
		t.Error("the responses route", err)
	}
	if !chat.SupportsImages() || !routeProvider(t, Codex, "gpt", "").SupportsImages() {
		t.Error("image support")
	}
	// A tool result cannot carry an image.
	result := ToolMessage("call-1", "result", false)
	result.Images = []ImagePart{part(t, "image/png")}
	request := look(part(t, "image/png"))
	request.Messages = append(request.Messages, result)
	if _, err := chat.Payload(request); err == nil {
		t.Error("a tool image was sent")
	}

	codex := routeProvider(t, Codex, "gpt-6.1-sol", "")
	request = look(part(t, "image/png"))
	request.Messages = append(request.Messages, UserMessage("run /skill:format-commit"))
	sent = body(t, codex, request)
	expect(t, sent, "input_text", "input", 0, "content", 0, "type")
	expect(t, sent, "look", "input", 0, "content", 0, "text")
	expect(t, sent, `Image 1 source (untrusted): "shot.png"`, "input", 0, "content", 1, "text")
	expect(t, sent, "input_image", "input", 0, "content", 2, "type")
	isData(at(sent, "input", 0, "content", 2, "image_url"))
	expect(t, sent, "run /skill:format-commit", "input", 1, "content", 0, "text")

	request = look(part(t, "image/png"))
	request.Messages[0].Text = ""
	sent = body(t, codex, request)
	if content, _ := at(sent, "input", 0, "content").([]any); len(content) != 2 {
		t.Error(content)
	}
	expect(t, sent, `Image 1 source (untrusted): "shot.png"`, "input", 0, "content", 0, "text")
	isData(at(sent, "input", 0, "content", 1, "image_url"))
	request.Messages[0].Role = "assistant"
	if _, err := codex.Payload(request); err == nil || !strings.Contains(err.Error(), "only permitted on user messages") {
		t.Error(err)
	}
}

func TestStripImagesKeepsEverythingElse(t *testing.T) {
	mixed := Message{Role: "user", Text: "keep this text", Images: []ImagePart{part(t, "image/jpeg")},
		ProviderData: []byte(`{"spore_reasoning":"keep"}`), ToolCalls: []ToolCall{{ID: "call-1", Name: "read", Arguments: []byte(`{}`)}}}
	request := Request{Messages: []Message{{Role: "user", Images: []ImagePart{part(t, "image/png")}}, mixed}}
	if removed := request.StripImages(); removed != 2 || request.HasImages() {
		t.Fatal(removed)
	}
	got := request.Messages[1]
	if request.Messages[0].Text != "" || got.Text != mixed.Text || len(got.ToolCalls) != 1 ||
		string(got.ProviderData) != string(mixed.ProviderData) || request.StripImages() != 0 {
		t.Error(got)
	}
}
