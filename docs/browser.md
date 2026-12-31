# Browser automation

Browser automation is optional. Spore has two tools for it: `browser_use` for web pages, and
`computer_use` for the desktop. Both are off by default.

## Session browser (`browser_use`)

`browser_use` keeps one headless Chromium open for the session, so tabs and cookies stay between
calls. The actions are `start`, `run`, `status`, and `close`. `start` with `fresh=true` replaces
the browser. A session switch closes it. In `lax` approval mode it runs without a prompt. It does
not need a project command file.

### Install

1. Install Node 20 or later.
2. Enable the `browser_use` tool.
3. Open `/settings`, go to Extensions, select Browser, and press `i`.

The install needs EXEC mode and web network access. It puts a pinned `playwright-core` 1.63.0 and
headless shell in `~/.local/share/spore/browser/`. Spore checks a SHA-256 over the extracted files.
Spore then restarts when it is idle. Without the extension, Spore does not register the tool and
shows these steps. Only amd64 Linux is supported.

### Limits

- Container backends refuse it. Without a sandbox backend, Chromium has only its own sandbox.
- A URL uses `http` or `https`, has at most 2048 characters, and carries no credentials.
- A selector has at most 512 characters, and typed text or an expression at most 4096.
- The host must have the usual Chromium system libraries.
- With `sandbox_network` on, it can open any `http` and `https` origin, including local services.
  With `sandbox_network` off, it refuses every URL.
- Chromium keeps its own sandbox. For this process only, Bubblewrap allows nested user namespaces.
- The metadata address check covers literal addresses, not names that resolve to them.
- It does not check WebRTC traffic. It fetches requests outside the browser HTTP cache.
- A document redirect becomes a new navigation. Other redirects are refused.
- Screenshots are new PNG files in `.agent-work/browser-use`. The path of the model gives only the
  name. Spore removes files there after 48 hours, when the next screenshot or picture starts.
- The model sees the page: after each command except `read`, the next request carries a picture of
  it. The model must accept images. The history keeps none, and the tool card shows a copy from the
  session images. Pictures go to the model provider, and secret filtering does not apply to them.
- Saved profiles are not connected.

### Downloads

Downloads are blocked by default. To allow them, open `/settings`, go to AI Capabilities, and turn
on **Browser downloads** (`browser_downloads`). Pages can then save several files at once without a
prompt.

- Files go to `.agent-work/downloads` when it exists, and to `<state_dir>/downloads` otherwise. See
  [downloads](permissions.md#downloads-and-uploads). Spore prunes the folder after 48 hours.
- A name that is taken gets a number. No file is replaced. The mode is 0600.
- A name that matches a built-in secret file rule changes, for example `server.pem.download`. A
  download that matches a path rule of your own stops the browser.
- Each browser saves at most 100 files and 1 GiB. The size is checked after a file finishes.
- The answer lists each file. `downloading` counts files that are not finished. `close` cancels them.
- A download request skips the request filter. The browser itself refuses the metadata addresses.

## Computer Use (`computer_use`)

`computer_use` lets the model see and control a Sway or GNOME desktop. It is off by default. Turn it
on in `/settings`, in AI Capabilities, then Tools.

Each action ends with a screenshot of one monitor. The next model request carries that image, so the
model looks, acts, and looks again. The model must accept images. The history keeps no image, and the
tool card shows a copy from the session images.

- Actions: `screenshot`, `windows`, `focus`, `elements`, `click`, `double_click`, `right_click`,
  `move`, `drag`, `scroll`, `type`, `key`, `wait`, and `fill_submit`.
- On Sway it needs `swaymsg`, `grim`, and `ydotool` with `ydotoold`. Text with accents also needs
  `wtype`. It sets the US layout on the `ydotool` keyboard only. Your keyboards do not change.
- On GNOME it needs `busctl` and the [Spore Shell extension](#gnome).
- Element selectors need `python3` with `python-gobject` and `at-spi2-core`.
- The programs run on the host, outside the sandbox. PLAN mode refuses the tool.
- With approvals on, the first action asks. Allow always covers this workspace. With approvals off
  or in YOLO mode, nothing asks.
- The window that runs Spore gets no mouse or keyboard input, also inside tmux. If Spore cannot find
  that window, only screenshots work. This check does not stop a change of focus during an action.

Simple inputs (`focus`, `type`, `move`, and common editing keys) settle for 150 ms. Clicks,
submission, and other navigation-sensitive actions keep the 700 ms default. `wait_ms` overrides the
final delay, including zero; screenshot and discovery actions do not wait. Use `wait` only if the
returned screenshot still shows loading.

For a single-line field already located in the screenshot, `fill_submit` with `x`, `y`, and `text`
clicks the field, selects its contents, types the replacement, and presses Enter. It checks the
focused window before each keyboard step, with two 150 ms input-delivery waits and one final
navigation wait. It returns one screenshot before the model chooses another target. It refuses
multiline text, control characters, and the Spore window. If it stops partway through, take a fresh
screenshot before retrying; the field may already have changed. This is not a general action batch.

A model with this tool can do what you can do on the desktop. It can open a terminal and run commands
without the sandbox. The screenshots go to the model provider with everything that is visible, and
secret filtering does not apply to images. Text on the screen can try to instruct the model.

### GNOME

GNOME gives outside programs no window list, so Spore uses a Shell extension. From the Spore source:

1. Run `make gnome-extension`.
2. Log out and in.
3. Run `gnome-extensions enable spore-desktop@spore`.

While the extension is enabled, every program of your user on the session bus can take screenshots
and send input, without a question. The Bubblewrap sandbox does not reach that bus. Disable the
extension when you do not use it: `gnome-extensions disable spore-desktop@spore`.

In an app with a text field, `type` goes through the input method and works with any keyboard layout.
Elsewhere it sends key presses, and characters that the current layout lacks are lost.

### Selectors

The model names windows and elements by an ID from a list. It writes no selector itself.

- `windows` lists the windows as `w<number>`, with the app, title, and workspace. `focus` goes
  to one.
- `elements` lists up to 150 visible buttons and fields of one window as `e1`, `e2`, and so on. Then
  `click` with `ref` presses one, and `type` with `ref` and `text` replaces the text of one. The app
  does the action, so the pointer and the keyboard stay where they are.
- An element action is refused when the role or name of the element changed since the list.
- The window that runs Spore gets no element action either.
- Confirmed absence of elements is remembered for that window ID and process, not for all windows
  of an app. Later screenshots include its ID in `coordinate_windows`, and `windows` marks it for
  coordinate input. `focused_window_id` identifies the focused window. Title changes do not repeat
  discovery. Closed/replaced windows and session resets clear the cache; transient helper errors
  are not cached. After enabling accessibility or changing the page, use `elements` with
  `retry_elements: true` to probe again.

Element selectors use the Linux accessibility tree (AT-SPI), which many desktops have turned off.
Turn it on, then restart the apps:

```
busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true
```

Support differs between apps. Qt, Firefox, Chromium, and Electron apps can need their own settings.
Games, canvases, and most terminals expose few or no elements; use coordinates there. For web pages,
`browser_use` has CSS selectors.

## Verification

`internal/harness/browser_use_test.go` covers the tool. `internal/sandbox/adapters_test.go` covers
the adapter session: refused commands and URLs, malformed answers, and cancellation.
`TestBrowserUseRealChromium` runs a real headless Chromium only when `SPORE_BROWSER_CORE` and
`SPORE_BROWSER_SHELL` are set.
