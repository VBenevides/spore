package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strconv"
	"strings"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const (
	loginInputBytes   = 16384
	loginPanelRows    = 22
	loginMaskLimit    = 128
	endpointKeyField  = 2
	endpointLabelWide = 10
)

var (
	endpointLabels = [3]string{"Name", "URL", "API key"}
	endpointHints  = [3]string{
		"It appears as oapi_NAME. Use lowercase letters, digits, - or _.",
		"Use HTTPS, or HTTP for localhost.",
		"Optional. Leave it empty if the endpoint needs no key.",
	}
	endpointLimits = [3]int{64, 4096, loginInputBytes}
)

type loginAction uint8

const (
	loginNoAction loginAction = iota
	loginOpen
	loginCopy
)

// loginForm is the open authentication panel. Its editors are separate from
// the composer, so a secret never reaches the drafts or the history.
type loginForm struct {
	provider  string
	url       string
	userCode  string
	expires   uint64
	automatic bool
	// attempt is the id of the login request that notifications name.
	attempt  string
	input    Editor
	endpoint *endpointForm
	hits     map[int]loginAction
	area     Rect
}

// endpointForm takes the name, URL and key of a compatible endpoint.
type endpointForm struct {
	fields  [3]Editor
	active  int
	first   int
	problem string
	saving  bool
}

func (f *endpointForm) fill(field int, text string) {
	editor := &f.fields[field]
	used := len([]rune(editor.Text()))
	for _, c := range text {
		if !unicode.IsControl(c) && used < endpointLimits[field] {
			editor.Insert(c)
			used++
		}
	}
}

func (f *endpointForm) title() string {
	if f.first == 0 {
		return "Add an OpenAI-compatible endpoint"
	}
	return "Update an OpenAI-compatible endpoint"
}

func (f *endpointForm) step(delta int) {
	count := len(endpointLabels) - f.first
	f.active = f.first + (f.active-f.first+delta+count)%count
}

// editLine applies the editing keys of a one-line field.
func editLine(editor *Editor, key Key, limit int) {
	switch {
	case key.Code == KeyBackspace:
		editor.Backspace()
	case key.Code == KeyDelete:
		editor.Delete()
	case key.Code == KeyLeft:
		editor.Left(false)
	case key.Code == KeyRight:
		editor.Right(false)
	case key.Code == KeyHome:
		editor.Home(false)
	case key.Code == KeyEnd:
		editor.End(false)
	case key.Ctrl() && key.IsChar('u'):
		editor.KillToLineStart()
	case key.Code == KeyChar && !key.Ctrl() && !unicode.IsControl(key.Rune) && len(editor.Text()) < limit:
		editor.Insert(key.Rune)
	}
}

// loginMenu lists the two login categories, and then their providers.
func loginMenu(a *app) *picker {
	category := &picker{kind: pickerLogin, title: "Log in"}
	add := func(label, title string, subscription bool) {
		category.items = append(category.items, pickerChoice{label: label, open: func() {
			menu := &picker{kind: pickerLogin, title: title, back: category}
			for _, provider := range protocol.Providers {
				if subscription && !provider.Login.Subscription() || !subscription && !provider.Login.APIKey() {
					continue
				}
				name := provider.Name
				menu.items = append(menu.items, pickerChoice{
					label: loginLabel(name, subscription),
					open:  func() { _ = a.startLogin(name) }, // The request shows a failure.
				})
			}
			a.picker = menu
		}})
	}
	add("Subscription", "Log in · Subscription", true)
	add("API Keys", "Log in · API Keys", false)
	return category
}

func loginLabel(provider string, subscription bool) string {
	if provider == "opencode-go" && subscription {
		return "opencode-go · Go subscription (OAuth)"
	}
	labels := map[string]string{
		"codex":             "Codex · ChatGPT subscription",
		"claude":            "Claude · subscription",
		"commandcode-sub":   "Command Code · subscription",
		"openai":            "OpenAI · API key (API billing)",
		"openai-compatible": "OpenAI-compatible Endpoint · API key (optional)",
		"anthropic":         "Anthropic · API key (API billing)",
		"commandcode":       "Command Code · API key",
		"opencode":          "opencode · API key",
		"opencode-go":       "opencode-go · API key",
	}
	return firstOf(labels[provider], provider)
}

// startLogin asks for the login challenge of a provider.
func (a *app) startLogin(provider string) error {
	var attempt string
	err := a.openMenu(protocol.LoginCommand{Provider: provider}, func(value map[string]jsontext.Value) (*picker, string) {
		return nil, a.challenge(value, attempt)
	})
	if err != nil {
		return err
	}
	attempt = a.requested
	a.picker.cancel = a.cancelLogin
	return nil
}

// challenge validates a login reply and opens its form. It returns the reason
// for a refusal.
func (a *app) challenge(value map[string]jsontext.Value, attempt string) string {
	provider := stringValue(value["provider"])
	if !protocol.KnownProvider(provider) {
		return "Invalid login provider."
	}
	form := &loginForm{provider: provider, automatic: boolValue(value["automatic"])}
	visible := func(text string, limit int) bool {
		return text != "" && len(text) <= limit && !strings.ContainsFunc(text, unicode.IsControl)
	}
	method, address := stringValue(value["method"]), stringValue(value["url"])
	commandCode := provider == "commandcode" || provider == "commandcode-sub"
	switch method {
	case "api_key", "compatible_name", "compatible_endpoint", "compatible_key":
		if method == "api_key" && commandCode && address == "https://commandcode.ai/studio" {
			form.url = address
		}
	case "device":
		for _, key := range []string{"url", "verification_url"} {
			candidate := stringValue(value[key])
			if visible(candidate, authorizationURLBytes) && (strings.HasPrefix(candidate, "https://") || strings.HasPrefix(candidate, "http://")) {
				form.url = candidate
				break
			}
		}
		form.userCode, form.expires = stringValue(value["user_code"]), snapshotUint(value["expires_in"])
		switch {
		case form.url == "":
			return "Invalid device login URL."
		case !visible(form.userCode, 256):
			return "Invalid device login code."
		case form.expires == 0:
			return "Invalid device login expiry."
		}
	case "oauth":
		if !visible(address, authorizationURLBytes) ||
			!strings.HasPrefix(address, "https://auth.openai.com/oauth/authorize?") &&
				!strings.HasPrefix(address, "https://claude.ai/oauth/authorize?") {
			return "Invalid login URL."
		}
		form.url = address
	default:
		return "Invalid login method."
	}
	if form.url != "" {
		form.attempt = attempt
	}
	if notice := stringValue(value["notice"]); notice != "" {
		a.note(notice)
	}
	if name, saved := strings.CutPrefix(provider, protocol.EndpointPrefix); saved || provider == "openai-compatible" {
		endpoint := &endpointForm{}
		if saved && method != "compatible_name" {
			endpoint.fill(0, name)
			endpoint.first, endpoint.active = 1, 1
		}
		endpoint.fill(1, stringValue(value["endpoint"]))
		form.endpoint = endpoint
	}
	a.login = form
	if commandCode && form.url != "" {
		a.openURL(form.url)
	}
	return ""
}

func (a *app) cancelLogin() {
	a.login = nil
	a.request(protocol.LoginCancelCommand{}, func(map[string]jsontext.Value, jsontext.Value, string) {})
}

// loginNotification applies the progress of a browser or device login.
func (a *app) loginNotification(raw jsontext.Value) {
	var params struct {
		ID      string `json:"login_id"`
		Status  string `json:"status"`
		Message string `json:"message"`
	}
	form := a.login
	if json.Unmarshal(raw, &params) != nil || form == nil || form.attempt == "" || params.ID != form.attempt {
		return
	}
	switch params.Status {
	case "completing":
		a.login = nil
		a.picker = &picker{kind: pickerWaiting, title: "Completing browser login", cancel: a.cancelLogin}
		// The final notification still has to reach this attempt.
		a.completing = form
	case "success":
		a.login = nil
		a.state.CommandNote(firstOf(params.Message, "Login finished."))
		a.showInSettings()
	case "failed":
		a.login = nil
		a.note(firstOf(sentence(params.Message), "Login failed."))
	case "manual":
		form.automatic = false
		a.note(firstOf(params.Message, "Paste the redirect URL to complete login."))
	}
}

// finishLogin sends the secret input of the open form.
func (a *app) finishLogin(form *loginForm, command protocol.Command) {
	a.request(command, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
		// A cancelled or already finished login ignores the late reply.
		if a.login != form {
			return
		}
		switch {
		case failure != "" && form.endpoint != nil:
			// The form keeps its values, so the user can correct one.
			form.endpoint.saving, form.endpoint.problem = false, failure
		case failure != "":
			a.login = nil
			a.note(failure)
		default:
			a.login = nil
			a.state.CommandNote(firstOf(stringValue(value["message"]), "Signed in. Use /model to select a route."))
			a.showInSettings()
		}
	})
}

func (a *app) loginKey(key Key) {
	form := a.login
	if key.Code == KeyEsc || key.Ctrl() && key.IsChar('c') {
		a.cancelLogin()
		return
	}
	if form.endpoint != nil {
		a.endpointKey(form, key)
		return
	}
	switch {
	case key.Ctrl() && key.IsChar('o') && form.url != "":
		a.loginAct(loginOpen)
	case key.Ctrl() && key.IsChar('x') && form.url != "":
		a.loginAct(loginCopy)
	case key.Code == KeyEnter:
		text := form.input.Text()
		switch {
		case form.userCode != "":
			a.note("This device login finishes automatically; wait for approval or press Esc.")
		case strings.TrimSpace(text) == "" || len(text) > loginInputBytes:
			a.note("Enter the requested login input (at most 16 KiB).")
		default:
			form.input = Editor{}
			a.finishLogin(form, protocol.LoginCompleteCommand{Input: protocol.NewSensitiveInput(text)})
		}
	default:
		editLine(&form.input, key, loginInputBytes)
	}
}

func (a *app) endpointKey(form *loginForm, key Key) {
	endpoint := form.endpoint
	if endpoint.saving {
		return
	}
	switch {
	case key.Code == KeyDown || key.Code == KeyTab && !key.Shift:
		endpoint.step(1)
	case key.Code == KeyUp || key.Code == KeyBackTab || key.Code == KeyTab:
		endpoint.step(-1)
	case key.Code == KeyEnter && endpoint.active != endpointKeyField:
		endpoint.step(1)
	case key.Code == KeyEnter:
		var values [3]string
		for index := range values {
			values[index] = endpoint.fields[index].Text()
		}
		for index, value := range values[:endpointKeyField] {
			if strings.TrimSpace(value) == "" {
				endpoint.active, endpoint.problem = index, "Enter the "+endpointLabels[index]+"."
				return
			}
		}
		endpoint.problem, endpoint.saving = "", true
		a.finishLogin(form, protocol.LoginEndpointCommand{
			Name: strings.TrimSpace(values[0]), URL: strings.TrimSpace(values[1]),
			Key: protocol.NewSensitiveInput(values[endpointKeyField]),
		})
	default:
		editLine(&endpoint.fields[endpoint.active], key, endpointLimits[endpoint.active])
	}
}

func (a *app) loginPaste(text string) {
	form := a.login
	if endpoint := form.endpoint; endpoint != nil {
		if !endpoint.saving {
			endpoint.fill(endpoint.active, strings.TrimSpace(text))
		}
		return
	}
	for _, c := range strings.TrimSpace(text) {
		if !unicode.IsControl(c) && len(form.input.Text()) < loginInputBytes {
			form.input.Insert(c)
		}
	}
}

func (a *app) loginAct(action loginAction) {
	form := a.login
	switch {
	case action == loginOpen:
		a.openURL(form.url)
	case action == loginCopy && form.userCode != "":
		a.copyValue(form.userCode, "Device code copied.")
	case action == loginCopy:
		a.copyValue(form.url, "Authorization URL copied.")
	}
}

func (a *app) loginClick(x, y int) {
	if form := a.login; form != nil && x >= form.area.X && x < form.area.X+form.area.Width {
		if action := form.hits[y]; action != loginNoAction {
			a.loginAct(action)
		}
	}
}

func (f *loginForm) instructions() []string {
	commandCode := f.provider == "commandcode" || f.provider == "commandcode-sub"
	switch {
	case f.userCode != "":
		return []string{
			"Log in to " + f.provider + " subscription · approve in your browser",
			"Open: " + f.url, "Code: " + f.userCode,
			"Waiting for browser approval · code expires in " + strconv.FormatUint(f.expires, 10) + "s",
			"This login finishes automatically. Input is hidden. Esc cancels.",
		}
	case f.url != "" && commandCode:
		return []string{
			"Log in to Command Code · sign in on the site, then copy a Provider API key",
			"Open: " + f.url,
			"Paste the API key below. Input is hidden. Ctrl+O open · Ctrl+X copy · Esc cancel",
		}
	case f.url != "":
		help := "Paste the full redirect URL or code#state below. Input is hidden."
		if f.automatic {
			help = "Waiting for browser approval. You can also paste the redirect URL below. Input is hidden."
		}
		return []string{"Log in to " + f.provider + " · Ctrl+O open · Ctrl+X copy URL · Esc cancel", f.url, help}
	}
	return []string{
		"Enter your " + f.provider + " API key below. Input is hidden. Esc cancels.",
		"This route uses API billing, not subscription access.",
	}
}

// wrapCells breaks a line at the cell width, inside words too, so that a long
// URL stays complete.
func wrapText(text string, width int) []string {
	var rows []string
	var row strings.Builder
	used := 0
	for _, c := range Sanitize(text) {
		cells := runeCellWidth(c)
		if c == '\n' || used+cells > width && used > 0 {
			rows = append(rows, row.String())
			row.Reset()
			used = 0
			if c == '\n' {
				continue
			}
		}
		row.WriteRune(c)
		used += cells
	}
	return append(rows, row.String())
}

func (a *app) drawLogin(screen Rect, theme Theme) {
	form := a.login
	rect := Panel(screen, loginPanelRows)
	a.canvas.Screen.HideCursor()
	inner := drawPanel(a.canvas, rect, "Authentication", theme, TokenBorder)
	line := func(row int, text string, style tcell.Style) {
		if row >= 0 && row < inner.Height {
			a.canvas.drawPatched(inner.X, inner.Y+row, inner.Width, PlainViewLine(text, style))
		}
	}
	if inner.Width < 16 || inner.Height < 5 {
		line(0, "Resize terminal. Esc back.", theme.Style(TokenText))
		return
	}
	if form.endpoint != nil {
		a.drawEndpoint(form.endpoint, inner, theme)
		return
	}
	form.hits, form.area = map[int]loginAction{}, inner
	row, body := 0, inner.Height-5
	for _, instruction := range form.instructions() {
		action := loginNoAction
		switch trimmed := strings.TrimSpace(instruction); {
		case strings.HasPrefix(trimmed, "Open: https://"), strings.HasPrefix(trimmed, "https://"):
			action = loginOpen
		case strings.HasPrefix(trimmed, "Code: "):
			action = loginCopy
		}
		style := theme.Style(TokenText)
		if action != loginNoAction {
			style = theme.Style(TokenCyan)
		}
		for _, text := range wrapText(instruction, inner.Width) {
			if row < body {
				line(row, text, style)
				if action != loginNoAction {
					form.hits[inner.Y+row] = action
				}
			}
			row++
		}
	}
	if len(form.hits) > 0 {
		for _, text := range wrapText("Click URL/O to open · Click code/X to copy · Ctrl+O open · Ctrl+X copy", inner.Width) {
			if row < body {
				line(row, text, theme.Style(TokenText))
			}
			row++
		}
	}
	if len(a.state.Notes) > 0 && time.Now().Before(a.state.NoticeDeadline) {
		line(inner.Height-5, ellipsize("[notice] "+a.state.Notes[len(a.state.Notes)-1], inner.Width, theme.ASCII), theme.Style(TokenText))
	}
	input := "> " + strings.Repeat("*", min(len([]rune(form.input.Text())), loginMaskLimit))
	line(inner.Height-3, input, theme.Selected())
	before := min(len([]rune(form.input.BeforeCursor())), loginMaskLimit)
	a.canvas.Screen.ShowCursor(inner.X+min(inner.Width-1, 2+before), inner.Y+inner.Height-3)
	hint := "Enter submits · Esc cancel"
	if form.url != "" {
		hint = "Ctrl+O open · Ctrl+X copy · Esc cancel"
	}
	line(inner.Height-1, hint, theme.Style(TokenMuted))
}

func (a *app) drawEndpoint(form *endpointForm, inner Rect, theme Theme) {
	line := func(x, row, width int, text string, style tcell.Style) {
		if row < inner.Height && width > 0 {
			a.canvas.drawPatched(inner.X+x, inner.Y+row, width, PlainViewLine(text, style))
		}
	}
	line(0, 0, inner.Width, form.title(), theme.Style(TokenText))
	width := inner.Width - endpointLabelWide
	for index, label := range endpointLabels {
		value := []rune(Sanitize(form.fields[index].Text()))
		caret := min(len([]rune(form.fields[index].BeforeCursor())), len(value))
		if index == endpointKeyField {
			value = []rune(strings.Repeat("*", min(len(value), loginMaskLimit)))
			caret = min(caret, loginMaskLimit)
		}
		// Scroll the value so that the caret stays inside the field.
		start, column := 0, cellSum(string(value[:caret]))
		for column >= width && start < caret {
			column -= runeCellWidth(value[start])
			start++
		}
		style := theme.Style(TokenText)
		if index == form.active && !form.saving {
			style = theme.Selected()
			a.canvas.Screen.ShowCursor(inner.X+endpointLabelWide+column, inner.Y+2+index)
		}
		line(0, 2+index, endpointLabelWide, label, theme.Style(TokenMuted))
		line(endpointLabelWide, 2+index, width, string(value[start:]), style)
	}
	line(0, 6, inner.Width, endpointHints[form.active], theme.Style(TokenMuted))
	switch {
	case form.saving:
		line(0, 7, inner.Width, "Saving…", theme.Style(TokenCyan))
	case form.problem != "":
		line(0, 7, inner.Width, form.problem, theme.Style(TokenError))
	}
	line(0, inner.Height-1, inner.Width, "Tab/↑↓ move · Enter next, saves on API key · Esc cancel", theme.Style(TokenMuted))
}
