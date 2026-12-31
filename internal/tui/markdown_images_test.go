package tui

import (
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

func imageOutputText(out RenderOutput) string {
	var text strings.Builder
	for _, line := range out.Lines {
		text.WriteString(line.Text())
		text.WriteByte('\n')
	}
	return text.String()
}

func TestAssistantMarkdownImages(t *testing.T) {
	workspace := t.TempDir()
	writePixels(t, filepath.Join(workspace, "shot (1).png"), 80, 40)
	for _, native := range []bool{false, true} {
		var jobs []func() func()
		store := &imageStore{native: native, later: func(job func() func()) { jobs = append(jobs, job) }}
		options := RenderOptions{Width: 80, Workspace: workspace, Theme: Theme{Mode: ColorTrueColor}, Images: store}
		section := Section{Kind: KindAssistant, Text: "Before\n![DP-1](<shot (1).png>)\nAfter"}
		RenderSection(section, options)
		if len(jobs) != 1 {
			t.Fatalf("native=%v: decode jobs=%d", native, len(jobs))
		}
		jobs[0]()()
		out := RenderSection(section, options)
		text := imageOutputText(out)
		if !strings.Contains(text, "▀") || !strings.Contains(text, "DP-1") || strings.Contains(text, "unavailable") {
			t.Fatalf("native=%v: missing preview or caption: %s", native, text)
		}
		if strings.Index(text, "Before") > strings.Index(text, "▀") || strings.Index(text, "After") < strings.Index(text, "▀") {
			t.Fatal("image moved away from its Markdown position")
		}
		if (len(out.Images) == 1) != native || len(out.Links) == 0 {
			t.Fatalf("native=%v: images=%d links=%d", native, len(out.Images), len(out.Links))
		}
	}
}

func TestMarkdownImageBoundaries(t *testing.T) {
	workspace, outside := t.TempDir(), t.TempDir()
	writePixels(t, filepath.Join(workspace, "shot.png"), 80, 40)
	writePixels(t, filepath.Join(outside, "secret.png"), 80, 40)
	if err := os.Symlink(outside, filepath.Join(workspace, "escape")); err != nil {
		t.Fatal(err)
	}
	session := filepath.Join(t.TempDir(), "s1", "images")
	if err := os.MkdirAll(session, 0o700); err != nil {
		t.Fatal(err)
	}
	writePixels(t, filepath.Join(session, "shot.png"), 80, 40)
	for _, test := range []struct {
		name, kind, text string
		preview          bool
	}{
		{"absolute workspace", KindAssistant, "![screen](" + filepath.Join(workspace, "shot.png") + ")", true},
		{"session", KindAssistant, "![](spore-session://s1/shot.png)", true},
		{"other session", KindAssistant, "![](spore-session://s2/shot.png)", false},
		{"external file", KindAssistant, "![](" + filepath.Join(outside, "secret.png") + ")", false},
		{"symlink escape", KindAssistant, "![](escape/secret.png)", false},
		{"traversal", KindAssistant, "![](../secret.png)", false},
		{"remote", KindAssistant, "![](https://example.com/a.png)", false},
		{"file URL", KindAssistant, "![](file:///etc/a.png)", false},
		{"empty destination", KindAssistant, "![]()", false},
		{"missing file", KindAssistant, "![](missing.png)", false},
		{"empty text", KindAssistant, "", false},
		{"incomplete", KindAssistant, "![shot](shot.png", false},
		{"normal link", KindAssistant, "[shot](shot.png)", false},
		{"inline code", KindAssistant, "`![shot](shot.png)`", false},
		{"fenced code", KindAssistant, "```md\n![shot](shot.png)\n```", false},
		{"user", KindUser, "![shot](shot.png)", false},
		{"tool output", KindTool, "TOOL bash\n![shot](shot.png)", false},
	} {
		t.Run(test.name, func(t *testing.T) {
			jobs := 0
			store := &imageStore{later: func(func() func()) { jobs++ }}
			out := RenderSection(Section{Kind: test.kind, Text: test.text}, RenderOptions{
				Width: 80, Workspace: workspace, Theme: Theme{Mode: ColorTrueColor}, Images: store,
				place: imagePlace{workspace: workspace, session: session},
			})
			if (jobs == 1) != test.preview || jobs > 1 {
				t.Fatalf("jobs=%d want preview=%v", jobs, test.preview)
			}
			if test.name == "missing file" && !strings.Contains(imageOutputText(out), "[Image preview unavailable]") {
				t.Fatal("missing preview diagnostic")
			}
		})
	}
}

func TestMarkdownImageDecodeInvalidatesTranscriptLayout(t *testing.T) {
	workspace := t.TempDir()
	writePixels(t, filepath.Join(workspace, "shot.png"), 80, 40)
	var jobs []func() func()
	var state ClientState
	state.Preferences = DefaultPreferences()
	state.setSnapshotField("workspace", workspace)
	state.Images = &imageStore{native: true, later: func(job func() func()) { jobs = append(jobs, job) }}
	state.View.Entries = []Entry{{Role: "assistant", Text: "![screen](shot.png)"}}
	canvas := viewportScreen(t, 80, 40)
	frame := TranscriptFrame{Area: Rect{0, 0, 80, 40}, Native: true}
	theme := Theme{Mode: ColorTrueColor}
	state.DrawTranscript(canvas, frame, theme)
	if len(jobs) != 1 {
		t.Fatalf("decode jobs=%d", len(jobs))
	}
	jobs[0]()()
	state.DrawTranscript(canvas, frame, theme)
	if !slices.ContainsFunc(state.NativeImages, func(image NativeImage) bool {
		return strings.HasPrefix(image.Key, "shot.png:")
	}) {
		t.Fatalf("cached transcript did not show the decoded image: %v", state.NativeImages)
	}
}

func TestMarkdownImageDecodeCannotFollowReplacedDirectory(t *testing.T) {
	workspace, outside := t.TempDir(), t.TempDir()
	directory := filepath.Join(workspace, "shots")
	if err := os.Mkdir(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	writePixels(t, filepath.Join(directory, "shot.png"), 80, 40)
	writePixels(t, filepath.Join(outside, "shot.png"), 80, 40)
	var work func() func()
	store := &imageStore{native: true, later: func(job func() func()) { work = job }}
	RenderSection(Section{Kind: KindAssistant, Text: "![](shots/shot.png)"}, RenderOptions{
		Width: 80, Workspace: workspace, Theme: Theme{Mode: ColorTrueColor}, Images: store,
	})
	if work == nil {
		t.Fatal("missing decode job")
	}
	if err := os.Rename(directory, directory+"-old"); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, directory); err != nil {
		t.Fatal(err)
	}
	work()()
	for _, entry := range store.entries {
		if len(entry.rgba) != 0 || len(entry.lines) != 0 {
			t.Fatal("decode read pixels outside the workspace")
		}
	}
}

func TestMarkdownImagePreviewLimit(t *testing.T) {
	workspace := t.TempDir()
	var text strings.Builder
	for i := range maxAttachments + 2 {
		name := strings.Repeat("x", i+1) + ".png"
		writePixels(t, filepath.Join(workspace, name), 80, 40)
		text.WriteString("![](" + name + ")\n")
	}
	jobs := 0
	store := &imageStore{later: func(func() func()) { jobs++ }}
	RenderSection(Section{Kind: KindAssistant, Text: text.String()}, RenderOptions{
		Width: 80, Workspace: workspace, Theme: Theme{Mode: ColorTrueColor}, Images: store,
	})
	if jobs != maxAttachments {
		t.Fatalf("decode jobs=%d, want %d", jobs, maxAttachments)
	}
}

func TestMarkdownImagesWithoutGraphics(t *testing.T) {
	workspace := t.TempDir()
	writePixels(t, filepath.Join(workspace, "shot.png"), 80, 40)
	for _, options := range []RenderOptions{
		{Width: 80, Workspace: workspace},
		{Width: 8, Workspace: workspace, Theme: Theme{Mode: ColorTrueColor}},
		{Width: 80, Workspace: workspace, Theme: Theme{Mode: ColorNone}},
	} {
		out := RenderSection(Section{Kind: KindAssistant, Text: "![screen](shot.png)"}, options)
		if len(out.Images) != 0 || len(out.Links) == 0 || strings.Contains(imageOutputText(out), "▀") {
			t.Fatal("text fallback lost its link or emitted pixels")
		}
	}
}
