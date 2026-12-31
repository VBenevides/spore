package tui

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

// desktopLog records desktop programs and their input.
func desktopLog(a *app, fail bool) *[]string {
	calls := &[]string{}
	a.desktop = func(_ context.Context, input, name string, args ...string) error {
		*calls = append(*calls, strings.Join(append([]string{name, input}, args...), " "))
		if fail {
			return errors.New("missing")
		}
		return nil
	}
	return calls
}

func TestLoginMenuSendsMaskedKey(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/login")
	a.press(tcell.KeyDown, 0)
	a.press(tcell.KeyEnter, 0)
	if !strings.Contains(a.text(), "Log in · API Keys") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEsc, 0)
	if a.picker == nil || a.picker.title != "Log in" || len(sender.commands) != 0 {
		t.Fatal("Escape must return to the categories")
	}
	a.press(tcell.KeyEnter, 0)
	a.press(tcell.KeyEnter, 0)
	if sender.last() != (protocol.LoginCommand{Provider: "openai"}) {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"provider":"openai","method":"api_key"}`)
	a.typeText("sk-sec")
	a.pasted("ret\n")
	screen := a.text()
	if strings.Contains(screen, "secret") || !strings.Contains(screen, "> *********") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEnter, 0)
	sent, ok := sender.last().(protocol.LoginCompleteCommand)
	if !ok || sent.Input.Expose() != "sk-secret" || a.editor.Text() != "" || len(a.editor.history) != 1 {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"result":{"message":"Signed in to openai."}`)
	if a.login != nil || !strings.Contains(a.text(), "Signed in to openai.") {
		t.Fatal(a.text())
	}
}

func TestDeviceLoginFollowsNotifications(t *testing.T) {
	a, sender := readyApp(t)
	calls := desktopLog(a, false)
	a.enter("/login codex")
	attempt := a.requested
	a.respond(t, sender, `"result":{"provider":"codex","method":"device","url":"https://opencode.ai/console/device","user_code":"AB-12","expires_in":600}`)
	if screen := a.text(); !strings.Contains(screen, "Code: AB-12") || !strings.Contains(screen, "expires in 600s") || !strings.Contains(screen, "Click URL/O to open") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyCtrlO, tcell.ModCtrl)
	a.press(tcell.KeyCtrlX, tcell.ModCtrl)
	want := []string{"xdg-open  https://opencode.ai/console/device", "wl-copy AB-12"}
	if strings.Join(*calls, "|") != strings.Join(want, "|") {
		t.Fatal(*calls)
	}
	a.press(tcell.KeyEnter, 0)
	if len(sender.commands) != 1 {
		t.Fatal("a device login takes no input")
	}
	notify := func(id, status string) {
		t.Helper()
		frame := `{"method":"login","params":{"login_id":"` + id + `","status":"` + status + `","message":"done ` + status + `"}}`
		if err := a.server(ServerMessage{Frame: []byte(frame)}); err != nil {
			t.Fatal(err)
		}
	}
	notify("other", "failed")
	if a.login == nil {
		t.Fatal("a notification of another attempt closed the form")
	}
	notify(attempt, "completing")
	if a.login != nil || a.picker == nil {
		t.Fatal("completion must wait")
	}
	notify(attempt, "success")
	if a.login != nil || a.picker != nil || !strings.Contains(a.text(), "done success") {
		t.Fatal(a.text())
	}
}

func TestEscapeCancelsLoginAndDropsLateReply(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/login claude")
	a.press(tcell.KeyEsc, 0)
	if sender.last() != (protocol.LoginCancelCommand{}) {
		t.Fatal(sender.commands)
	}
	frame := `{"id":"1","result":{"provider":"claude","method":"oauth","url":"https://claude.ai/oauth/authorize?x=1"}}`
	if err := a.server(ServerMessage{Frame: []byte(frame)}); err != nil {
		t.Fatal(err)
	}
	if a.login != nil || a.picker != nil {
		t.Fatal("a late challenge reopened the login")
	}
}

func TestEndpointFormRequiresFieldsAndKeepsValues(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/login openai-compatible")
	a.respond(t, sender, `"result":{"provider":"openai-compatible","method":"compatible_name"}`)
	a.press(tcell.KeyUp, 0)
	a.press(tcell.KeyEnter, 0)
	if a.login.endpoint.problem != "Enter the Name." || len(sender.commands) != 1 {
		t.Fatal(a.login.endpoint.problem)
	}
	a.typeText("local")
	a.press(tcell.KeyTab, 0)
	a.typeText("http://localhost:8080/v1")
	a.press(tcell.KeyEnter, 0)
	a.typeText("k3y")
	if screen := a.text(); strings.Contains(screen, "k3y") || !strings.Contains(screen, "local") {
		t.Fatal(screen)
	}
	a.press(tcell.KeyEnter, 0)
	sent, ok := sender.last().(protocol.LoginEndpointCommand)
	if !ok || sent.Name != "local" || sent.URL != "http://localhost:8080/v1" || sent.Key.Expose() != "k3y" {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, `"error":{"message":"URL refused"}`)
	if screen := a.text(); !strings.Contains(screen, "URL refused") || !strings.Contains(screen, "local") {
		t.Fatal(screen)
	}
}

func TestAuthorizationURLAllowlist(t *testing.T) {
	for value, ok := range map[string]bool{
		"https://claude.ai/oauth/authorize?a=1":           true,
		"https://auth.openai.com/oauth/authorize?a=1":     true,
		"https://commandcode.ai/studio":                   true,
		"https://commandcode.ai/studio?x=1":               false,
		"https://claude.ai/oauth/authorize":               false,
		"http://claude.ai/oauth/authorize?a=1":            false,
		"https://claude.ai.evil.test/oauth/authorize?a=1": false,
		"https://user@claude.ai/oauth/authorize?a=1":      false,
		"https://claude.ai:8443/oauth/authorize?a=1":      false,
		"https://claude.ai/oauth/authorize?a=%0a":         false,
		"https://claude.ai/oauth/authorize?a=1#f":         false,
		"https://claude.ai/oauth/authorize?a= 1":          false,
	} {
		if err := validAuthorizationURL(value); (err == nil) != ok {
			t.Error(value, err)
		}
	}
}

func TestDesktopEnvironmentDropsSecrets(t *testing.T) {
	t.Setenv("OPENAI_API_KEY", "secret")
	t.Setenv("DISPLAY", ":9")
	env := strings.Join(desktopEnvironment(), "\n")
	if strings.Contains(env, "OPENAI_API_KEY") || !strings.Contains(env, "DISPLAY=:9") {
		t.Fatal(env)
	}
}

func TestMenusOpenOverSettings(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/login")
	if a.picker == nil || a.settings == nil || !strings.Contains(a.text(), "↑↓ move · Enter select · Esc back") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEsc, 0)
	if a.picker != nil || a.settings == nil || len(sender.commands) != 0 {
		t.Fatal("Escape must return to the settings window")
	}
	a.draw()
	if a.state.ComposerArea != nil {
		t.Fatal("the settings window hides the composer")
	}
	a.background()
	if sender.last() != (protocol.GetSettingsCommand{}) {
		t.Fatal(sender.commands)
	}
	a.press(tcell.KeyEsc, 0)
	if a.settings != nil || !strings.Contains(a.text(), "Enter send") {
		t.Fatal(a.text())
	}
}
