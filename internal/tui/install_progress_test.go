package tui

import (
	"strings"
	"testing"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestInstallShowsDownloadProgress(t *testing.T) {
	a, sender := openSettingsApp(t, "/settings", settingRow("extensions.browser", "boolean", false),
		settingRow("extensions.browser.installed", "boolean", false))
	a.settings.openGroup(tabExtensions)
	a.typeText("i")
	if command, ok := sender.last().(protocol.InstallExtensionCommand); !ok || command.Name != "browser" {
		t.Fatal(sender.commands)
	}
	notify := func(params string) {
		t.Helper()
		frame := `{"method":"install_progress","params":` + params + `}`
		if err := a.server(ServerMessage{Frame: jsontext.Value(frame)}); err != nil {
			t.Fatal(err)
		}
	}
	shows := func(want string) {
		t.Helper()
		if screen := a.text(); !strings.Contains(screen, want) {
			t.Fatalf("want %q\n%s", want, screen)
		}
	}
	shows("Installing extension...")
	notify(`{"name":"browser","stage":"Downloading headless-shell","done":0,"total":0}`)
	shows("Downloading headless-shell")
	notify(`{"name":"browser","stage":"Downloading headless-shell","done":52428800,"total":104857600}`)
	shows("Downloading headless-shell [███████████████░░░░░░░░░░░░░░░]  50% 50.0 MB / 100.0 MB")
	// Another installation does not move this bar.
	notify(`{"name":"ouro","stage":"Building Ouro from source","done":0,"total":0}`)
	shows(" 50% 50.0 MB")
	notify(`{"name":"browser","stage":"Downloading headless-shell","done":3145728,"total":0}`)
	shows("Downloading headless-shell 3.0 MB")
	notify(`{"name":"browser","stage":"Extracting headless-shell","done":0,"total":0}`)
	shows("Extracting headless-shell")
	a.respond(t, sender, `"error":{"code":-32000,"message":"browser installation failed: extension download failed"}`)
	shows("Browser installation failed")
	if screen := a.text(); strings.Contains(screen, "Extracting") {
		t.Fatal(screen)
	}
}

func TestInstallProgressFitsANarrowLine(t *testing.T) {
	status := installStatus{Name: "browser", Stage: "Downloading headless-shell", Done: 1 << 20, Total: 2 << 20}
	for _, width := range []int{20, 50, 60, 76, 200} {
		line := status.line(width)
		if strings.Contains(line, "[") && len([]rune(line)) > width || !strings.Contains(line, "50%") {
			t.Error(width, line)
		}
	}
}
