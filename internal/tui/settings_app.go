package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"slices"
	"strings"

	"github.com/VBenevides/spore/internal/protocol"
)

const reloadReason = "reload before applying"

// openSettings shows the window at one tab and requests the snapshot.
func (a *app) openSettings(tab int, section string) error {
	window := newSettingsWindow(tab, section)
	if !a.request(protocol.GetSettingsCommand{}, a.settingsReply(window)) {
		return errRefused
	}
	a.settings = window
	return nil
}

// settingsReply loads a snapshot. It keeps drafts after a read and drops them
// after a save.
func (a *app) settingsReply(window *settingsWindow) reply {
	return func(_ map[string]jsontext.Value, result jsontext.Value, failure string) {
		var snapshot protocol.SettingsSnapshot
		valid := failure == "" && json.Unmarshal(result, &snapshot) == nil && snapshot.Entries != nil
		if valid {
			a.applySettings(result)
		}
		if a.settings != window {
			return
		}
		applied := window.saving
		window.saving, window.install = false, installStatus{}
		switch {
		case failure != "" && applied && !window.retried && strings.Contains(strings.ToLower(failure), reloadReason):
			// The revision moved. Read it again and send the same drafts.
			window.retried = true
			window.message = "Settings changed on the server. Reloading and saving again."
			a.reloadSettings(true)
		case failure != "":
			window.message = failure
		case !valid:
			window.message = "Invalid settings snapshot"
		default:
			drafts := window.drafts
			window.load(snapshot)
			if !applied {
				window.drafts = drafts
			}
			if window.openTab >= 0 {
				window.openGroup(window.openTab)
				window.openTab = -1
			}
			if window.openSection != "" {
				window.selectSection(window.openSection)
				window.openSection = ""
			}
			if applied {
				window.retried = false
				message, _ := snapshotObject(result)
				window.message = firstOf(Sanitize(stringValue(message["message"])), "Saved. Startup defaults apply when the server restarts; interface changes apply now.")
			}
			a.runSettings(window.usageEffect())
		}
	}
}

// reloadSettings reads the snapshot again. resave sends the drafts after it.
func (a *app) reloadSettings(resave bool) {
	window := a.settings
	if window == nil {
		return
	}
	load := a.settingsReply(window)
	a.request(protocol.GetSettingsCommand{}, func(value map[string]jsontext.Value, result jsontext.Value, failure string) {
		load(value, result, failure)
		if resave && failure == "" && a.settings == window {
			a.runSettings(window.apply())
		}
	})
}

// runSettings does the work that the window asked for.
func (a *app) runSettings(effect settingsEffect) {
	window := a.settings
	if window == nil {
		return
	}
	send := func(command protocol.Command, handle reply) {
		if !a.request(command, handle) {
			window.saving, window.install = false, installStatus{}
		}
	}
	switch effect.kind {
	case effectClose:
		a.settings = nil
	case effectApply:
		send(protocol.ApplySettingsCommand{Update: effect.update}, a.settingsReply(window))
	case effectInstall:
		send(protocol.InstallExtensionCommand{Name: effect.name}, a.settingsReply(window))
	case effectModels:
		a.openModelRoute(effect.name)
	case effectGoals:
		_ = a.goalCommand("/goal select", []string{"/goal", "select"}, nil)
	case effectPermissions:
		a.openPermissions(effect.name)
	case effectLogin:
		a.picker = loginMenu(a)
	case effectAccounts:
		_ = a.openAccounts(effect.name)
	case effectAddEndpoint:
		_ = a.startLogin("openai-compatible")
	case effectUsage:
		send(protocol.UsageCommand{}, func(value map[string]jsontext.Value, _ jsontext.Value, failure string) {
			if a.settings != window {
				return
			}
			// A failed read must not restart by itself. "r" retries it.
			window.usageRequested = true
			if accounts, ok := parseUsage(value["accounts"]); ok && failure == "" {
				a.state.RememberQuota(accounts)
				window.setUsage(a.state.UsageAccounts)
			} else {
				window.message = firstOf(failure, "Could not load account quotas")
			}
		})
	case effectYolo:
		a.confirm = &confirmation{
			prompt: "Switch YOLO for this session? This choice is saved when you reopen the session. YOLO allows unrestricted file access, including credentials, secrets, and files outside the workspace.",
			accept: func() {
				a.request(protocol.SetYoloCommand{}, a.noteReply(func(map[string]jsontext.Value) { a.reloadSettings(false) }))
			},
		}
	case effectProxy:
		action := "disable"
		if effect.enable {
			action = "enable"
		}
		send(protocol.APIProxyCommand{Action: protocol.ProxyAction{Action: action}}, func(_ map[string]jsontext.Value, _ jsontext.Value, failure string) {
			switch {
			case a.settings != window:
			case failure != "":
				window.message = failure
			default:
				a.reloadSettings(false)
			}
		})
	}
}

// openModelRoute opens the model menu. A route setting takes the choice as a
// draft instead of a model switch.
func (a *app) openModelRoute(key string) {
	window := a.settings
	if key == "provider" || key == "model" {
		key = ""
	}
	var decorate func(*picker)
	if key != "" {
		decorate = a.routeRows(window, key)
	}
	_ = a.openModels(protocol.ListModelsCommand{}, nil, decorate)
}

// routeRows makes each model row draft one setting.
func (a *app) routeRows(window *settingsWindow, key string) func(*picker) {
	return func(menu *picker) {
		draft := func(value jsontext.Value, note string) {
			window.drafts[key] = value
			window.message = note
			a.picker = nil
		}
		for index := range menu.items {
			item := &menu.items[index]
			route, ok := item.command.(protocol.SelectModelCommand)
			if !ok {
				continue
			}
			efforts := item.efforts
			item.command = nil
			if modelRouteKey(key) {
				item.open = func() {
					note := "Provider model ready. Press a to save it, d for current."
					switch {
					case slices.Contains(protocol.RoleKeys, key):
						note = "Custom role model ready. Press a to save it."
					case key == "pinned_model":
						note = "Pinned model ready. Press a to save it, x for auto."
					}
					draft(jsonOf(route.Provider+"/"+route.Model), note)
				}
				continue
			}
			item.open = func() {
				thinking := &picker{kind: pickerThinking, title: protocol.Title(key) + " thinking"}
				add := func(label string, level any) {
					thinking.items = append(thinking.items, pickerChoice{label: Sanitize(label), open: func() {
						draft(jsonOf(map[string]any{"provider": route.Provider, "model": route.Model, "thinking": level}),
							"Default model ready. Press a to save it.")
					}})
				}
				add("default (provider default)", nil)
				for _, level := range efforts {
					add(level, level)
				}
				thinking.back = menu
				a.picker = thinking
			}
		}
		// The proxy can follow the session model, which no model row means.
		if key == "api_proxy.provider_model" {
			follow := pickerChoice{label: "current (follow the session model)", open: func() {
				window.drafts[key] = jsonOf("current")
				window.message = "Provider model ready. Press a to save it, d for current."
				a.picker = nil
			}}
			menu.items = append([]pickerChoice{follow}, menu.items...)
			menu.selected++
		}
	}
}

// showInSettings repeats a result in the settings window that covers the chat.
func (a *app) showInSettings() {
	if a.settings != nil && a.state.CommandNoteText != nil {
		a.settings.message = *a.state.CommandNoteText
	}
}
