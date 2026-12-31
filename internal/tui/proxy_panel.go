package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

const (
	proxyPollInterval = 2 * time.Second
	proxyLabelWidth   = 21
	proxyMinWidth     = 32
	proxyMinHeight    = 8
	proxyPanelRows    = 26
)

type proxySettings struct {
	port, maxBody                uint64
	providerModel, compatibility string
}

// inlineValue is a one-line form of a string field.
func inlineValue(raw jsontext.Value) string {
	return strings.TrimSpace(strings.NewReplacer("\n", " ", "\t", " ").Replace(Sanitize(stringValue(raw))))
}

func parseProxySettings(raw jsontext.Value) (proxySettings, bool) {
	value, ok := snapshotObject(raw)
	s := proxySettings{9001, 16 * 1024 * 1024, "current", "auto"}
	if port, found := snapshotUintValue(value["port"]); found {
		s.port = port
	}
	if size, found := snapshotUintValue(value["max_body_bytes"]); found {
		s.maxBody = size
	}
	s.providerModel = firstOf(inlineValue(value["provider_model"]), s.providerModel)
	s.compatibility = firstOf(inlineValue(value["compatibility"]), s.compatibility)
	return s, ok
}

func humanBytes(bytes uint64) string {
	units := []string{"B", "KiB", "MiB", "GiB", "TiB"}
	value, unit := float64(bytes), 0
	for value >= 1024 && unit+1 < len(units) {
		value /= 1024
		unit++
	}
	return strconv.FormatFloat(math.Round(value*10)/10, 'f', -1, 64) + " " + units[unit]
}

func (s proxySettings) compact() string {
	return fmt.Sprintf("%s · %s · %d · %s", s.compatibility, s.providerModel, s.port, humanBytes(s.maxBody))
}

type proxyView struct {
	enabled       bool
	host, keyFile string
	port          uint64
	saved         proxySettings
	active        *proxySettings
}

func parseProxyView(status map[string]jsontext.Value) proxyView {
	v := proxyView{enabled: boolValue(status["enabled"]), keyFile: inlineValue(status["key_file"]),
		host: firstOf(inlineValue(status["host"]), "127.0.0.1")}
	v.saved, _ = parseProxySettings(status["configuration"])
	if active, ok := parseProxySettings(status["active_configuration"]); ok && v.enabled {
		v.active = &active
	}
	v.port = v.saved.port
	if port, ok := snapshotUintValue(status["port"]); ok {
		v.port = port
	}
	return v
}

// served is what the listener uses. While stopped, the saved values apply next.
func (v proxyView) served() proxySettings {
	if v.active != nil {
		return *v.active
	}
	return v.saved
}

func (v proxyView) testCommands() (string, string) {
	host := v.host
	if strings.Contains(host, ":") && (!strings.HasPrefix(host, "[") || !strings.HasSuffix(host, "]")) {
		host = "[" + host + "]"
	}
	return fmt.Sprintf("KEY=$(cat %q)", firstOf(v.keyFile, "<state>/auth/api-proxy.key")),
		fmt.Sprintf("curl -sS -H \"Authorization: Bearer $KEY\" http://%s:%d/v1/models", host, v.port)
}

// families reports which endpoint families the listener serves.
func (v proxyView) families(provider string) (openai, anthropic bool, note string) {
	settings := v.served()
	switch settings.compatibility {
	case "openai":
		return true, false, ""
	case "anthropic":
		return false, true, ""
	case "both":
		return true, true, ""
	case "auto":
		var family protocol.Family
		switch {
		case settings.providerModel != "current":
			family = protocol.RouteFamily(settings.providerModel)
		case provider != "":
			family = protocol.FamilyOf(provider)
		default:
			return true, true, "The session route decides which family is served until a provider is selected."
		}
		return family == protocol.FamilyOpenAI, family == protocol.FamilyAnthropic, ""
	}
	return true, true, "Unknown compatibility; endpoint availability is uncertain."
}

func proxyStatusLines(status map[string]jsontext.Value, provider string, width int, theme Theme) []ViewLine {
	if status["error"].Kind() == '"' {
		return []ViewLine{PlainViewLine(inlineValue(status["error"]), theme.Style(TokenWarning))}
	}
	v := parseProxyView(status)
	served, width := v.served(), max(1, width)
	label := func(text string) ViewSpan {
		return ViewSpan{fmt.Sprintf("%-*s", proxyLabelWidth, text), theme.Style(TokenMuted)}
	}
	field := func(name, value string, token Token) ViewLine {
		return ViewLine{label(name), {value, theme.Style(token)}}
	}
	line := func(text string, token Token) ViewLine { return PlainViewLine(text, theme.Style(token)) }
	section := func(text string) ViewLine { return PlainViewLine(text, theme.Style(TokenCyan).Bold(true)) }
	state, token := "stopped", TokenDisabled
	if v.enabled {
		state, token = "running", TokenEmerald
	}
	host := v.host
	if strings.Contains(host, ":") && !strings.HasPrefix(host, "[") {
		host = "[" + host + "]"
	}
	route := served.providerModel
	if route == "current" && provider != "" {
		route = "current (session: " + provider + ")"
	}
	config := "configuration"
	if v.enabled {
		config = "active_configuration"
	}
	reasoning, _ := snapshotObject(status[config])
	compatibility := ViewLine{label("Compatibility"), {served.compatibility, theme.Style(TokenText)}}
	switch served.compatibility {
	case "auto":
		compatibility = append(compatibility, ViewSpan{" (follows the session route)", theme.Style(TokenMuted)})
	case "openai", "anthropic", "both":
	default:
		compatibility[1].Style = theme.Style(TokenWarning)
	}
	keyFile := field("Key file", "not reported", TokenDisabled)
	if v.keyFile != "" {
		keyFile = field("Key file", ellipsize(v.keyFile, max(1, width-proxyLabelWidth), theme.ASCII), TokenText)
	}
	active := field("Active configuration", "none (listener stopped)", TokenDisabled)
	if v.active != nil {
		active = field("Active configuration", v.active.compact(), TokenText)
	}
	lines := []ViewLine{
		{label("Listener"), {state, theme.Style(token)}, {" · ", theme.Style(TokenMuted)},
			{fmt.Sprintf("http://%s:%d", host, v.port), theme.Style(TokenText)}},
		field("Route", route, TokenText),
		field("Reasoning", firstOf(inlineValue(reasoning["reasoning_level"]), "default"), TokenText),
		compatibility,
		field("Body limit", humanBytes(served.maxBody), TokenText),
		keyFile, active,
		field("Saved configuration", v.saved.compact(), TokenText),
	}
	if v.active != nil && *v.active != v.saved {
		lines = append(lines, line("Saved changes apply after /api-proxy disable then enable.", TokenWarning))
	}
	lines = append(lines, nil, section("Endpoints"))
	openai, anthropic, note := v.families(provider)
	endpoint := func(method, path string) {
		lines = append(lines, ViewLine{{fmt.Sprintf("%-5s", method), theme.Style(TokenMuted)}, {path, theme.Style(TokenText)}})
	}
	endpoint("GET", "/v1/models")
	if openai {
		endpoint("POST", "/v1/chat/completions")
		endpoint("POST", "/v1/responses")
	}
	if anthropic {
		endpoint("POST", "/v1/messages")
		endpoint("POST", "/v1/messages/count_tokens")
	}
	if note != "" {
		lines = append(lines, line(note, TokenMuted))
	}
	lines = append(lines, nil, section("Test"))
	if !v.enabled {
		lines = append(lines, line("Start with /api-proxy enable first.", TokenWarning))
	}
	key, curl := v.testCommands()
	return append(lines, line(key, TokenText), line(curl, TokenText),
		line("GET /v1/models checks the listener and route without a completion.", TokenMuted))
}

// proxyLogLines lists call metadata. It never shows bodies.
func proxyLogLines(status map[string]jsontext.Value, width int, theme Theme) []ViewLine {
	width = max(width, proxyMinWidth)
	showModel := width >= 72
	modelWidth := min(max(width-55, 10), 30)
	callWidth := 26
	if !showModel {
		callWidth = max(width-27, 10)
	}
	row := func(at, response, call, model, code string) ViewLine {
		text := fmt.Sprintf("%-8s  %9s  %-*s", at, response, callWidth, call)
		if showModel {
			text += fmt.Sprintf("  %-*s", modelWidth, model)
		}
		return PlainViewLine(text+fmt.Sprintf("  %4s", code), theme.Style(TokenText))
	}
	lines := []ViewLine{PlainViewLine("Last 30 calls (newest first)", theme.Style(TokenCyan).Bold(true)),
		row("UTC time", "Response", "Call", "Model", "HTTP")}
	// A long error continues on indented rows.
	failure := func(text string) {
		for _, part := range WordWrapLine(PlainViewLine(text, theme.Style(TokenWarning)), max(1, width-4)) {
			lines = append(lines, append(ViewLine{{"    ", theme.Style(TokenWarning)}}, part...))
		}
	}
	for _, key := range []string{"error", "log_error"} {
		if status[key].Kind() == '"' {
			failure(inlineValue(status[key]))
			break
		}
	}
	logs, _ := snapshotArray(status["logs"])
	if len(logs) == 0 {
		lines = append(lines, PlainViewLine("No calls recorded.", theme.Style(TokenText)))
	}
	number := func(raw jsontext.Value) string {
		if value, ok := snapshotUintValue(raw); ok {
			return strconv.FormatUint(value, 10)
		}
		return "-"
	}
	for index := len(logs) - 1; index >= max(0, len(logs)-30); index-- {
		entry, _ := snapshotObject(logs[index])
		at := snapshotUint(entry["time"]) % 86400
		lines = append(lines, row(fmt.Sprintf("%02d:%02d:%02d", at/3600, at/60%60, at%60), number(entry["duration_ms"]),
			ellipsize(inlineValue(entry["call"]), callWidth, theme.ASCII),
			ellipsize(inlineValue(entry["model"]), modelWidth, theme.ASCII), number(entry["status"])))
		if entry["error"].Kind() == '"' {
			failure(inlineValue(entry["error"]))
		}
	}
	return lines
}

// proxyState is the client side of the open proxy panel.
type proxyState struct {
	next time.Time
}

func (a *app) proxyCommand(source string, action protocol.ProxyAction) error {
	s := a.state
	if !a.request(protocol.APIProxyCommand{Action: action}, a.noteReply(func(value map[string]jsontext.Value) {
		raw, _ := json.Marshal(value, json.Deterministic(true))
		s.ProxyStatus, s.ProxyScroll = raw, 0
		a.proxy.next = time.Now().Add(proxyPollInterval)
		s.CommandSource = source
		defer func() { s.CommandSource = "" }()
		if boolValue(value["enabled"]) {
			s.CommandNote(fmt.Sprintf("API proxy running on 127.0.0.1:%d. Esc closes status.", snapshotUint(value["port"])))
		} else {
			s.CommandNote("API proxy stopped. Esc closes status.")
		}
	})) {
		return errRefused
	}
	return nil
}

// pollProxy reads the status again while the panel is open. It adds no note.
func (a *app) pollProxy(now time.Time) {
	s := a.state
	if s.ProxyStatus == nil || s.ProxyPolling || now.Before(a.proxy.next) {
		return
	}
	action := protocol.ProxyAction{Action: "status"}
	if stringValue(jsonObject(s.ProxyStatus)["view"]) == "logs" {
		action.Action = "log"
	}
	a.proxy.next = now.Add(proxyPollInterval)
	requested := a.requested
	s.ProxyPolling = a.request(protocol.APIProxyCommand{Action: action}, func(_ map[string]jsontext.Value, result jsontext.Value, failure string) {
		s.ProxyPolling = false
		if failure == "" && s.ProxyStatus != nil {
			s.ProxyStatus = result.Clone()
		}
	})
	a.requested = requested
}

func (a *app) proxyKey(key Key) {
	s := a.state
	plain := !key.Ctrl() && !key.Alt()
	scroll := func(delta int) {
		s.ProxyScroll = uint16(min(max(int(s.ProxyScroll)+delta, 0), math.MaxUint16))
	}
	switch {
	case key.Code == KeyEsc:
		s.ProxyStatus = nil
	case plain && (key.IsChar('l') || key.IsChar('L')):
		_ = a.proxyCommand("/api-proxy log", protocol.ProxyAction{Action: "log"})
	case plain && (key.IsChar('s') || key.IsChar('S')):
		_ = a.proxyCommand("/api-proxy status", protocol.ProxyAction{Action: "status"})
	case plain && key.IsChar('c'):
		first, second := parseProxyView(jsonObject(s.ProxyStatus)).testCommands()
		a.copyValue(first+"\n"+second, "Copied the test commands.")
	case key.Code == KeyUp:
		scroll(-1)
	case key.Code == KeyDown:
		scroll(1)
	case key.Code == KeyPageUp:
		scroll(-10)
	case key.Code == KeyPageDown:
		scroll(10)
	case key.Code == KeyHome:
		s.ProxyScroll = 0
	case key.Code == KeyEnd:
		s.ProxyScroll = math.MaxUint16
	}
}

func proxyRect(screen Rect) Rect {
	width := ModalWidthOf(screen.Width)
	height := min(max(0, screen.Height-2), proxyPanelRows)
	return Rect{screen.X + max(0, screen.Width-width)/2, screen.Y + max(0, screen.Height-height)/2, width, height}
}

func (a *app) drawProxy(rect Rect, theme Theme) {
	s := a.state
	status := jsonObject(s.ProxyStatus)
	logs := stringValue(status["view"]) == "logs"
	title := "API proxy status"
	if logs {
		title = "API proxy logs"
	}
	a.canvas.Screen.HideCursor()
	inner := drawPanel(a.canvas, rect, title, theme, TokenCyan)
	draw := func(row int, line ViewLine) {
		a.canvas.drawPatched(inner.X, inner.Y+row, inner.Width, line)
	}
	muted := theme.Style(TokenMuted)
	if inner.Width < proxyMinWidth || inner.Height < proxyMinHeight {
		if inner.Height > 0 {
			draw(0, PlainViewLine(ellipsize("Resize terminal. Esc closes.", inner.Width, theme.ASCII), muted))
		}
		return
	}
	lines := proxyStatusLines(status, inlineValue(s.Snapshot["provider"]), inner.Width, theme)
	if logs {
		lines = proxyLogLines(status, inner.Width, theme)
	}
	var rows []ViewLine
	for _, line := range lines {
		if len(line) == 0 {
			rows = append(rows, nil)
			continue
		}
		rows = append(rows, WordWrapLine(line, inner.Width)...)
	}
	body := inner.Height - 2
	s.ProxyScroll = uint16(min(int(s.ProxyScroll), max(0, len(rows)-body)))
	for row := 0; row < body && int(s.ProxyScroll)+row < len(rows); row++ {
		draw(row, rows[int(s.ProxyScroll)+row])
	}
	for row, hint := range []string{"L Logs · S Status · Esc close", "c copy test commands · Up/Down scroll"} {
		draw(body+row, PlainViewLine(ellipsize(hint, inner.Width, theme.ASCII), muted))
	}
}
