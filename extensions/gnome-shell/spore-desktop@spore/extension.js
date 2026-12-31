// The GNOME side of the computer_use tool of Spore. GNOME gives no outside
// program the windows or their places, so this serves them on the session bus,
// with screenshots and input. Windows and monitors have the form of swaymsg.
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Shell from 'gi://Shell';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

const INTERFACE = `<node><interface name="dev.spore.Desktop">
  <method name="Tree"><arg type="s" direction="out"/></method>
  <method name="Outputs"><arg type="s" direction="out"/></method>
  <method name="Screenshot">
    <arg type="i" direction="in"/><arg type="i" direction="in"/>
    <arg type="i" direction="in"/><arg type="i" direction="in"/>
    <arg type="s" direction="out"/>
  </method>
  <method name="Move"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="Button"><arg type="u" direction="in"/><arg type="b" direction="in"/></method>
  <method name="Focus"><arg type="t" direction="in"/></method>
  <method name="Type"><arg type="s" direction="in"/></method>
  <method name="Key"><arg type="as" direction="in"/></method>
</interface></node>`;

// X keysyms of the key names. A letter or a digit is its own keysym.
const KEYS = {
    ctrl: 0xffe3,
    shift: 0xffe1,
    alt: 0xffe9,
    super: 0xffeb,
    enter: 0xff0d,
    tab: 0xff09,
    esc: 0xff1b,
    backspace: 0xff08,
    delete: 0xffff,
    space: 0x20,
    up: 0xff52,
    down: 0xff54,
    left: 0xff51,
    right: 0xff53,
    home: 0xff50,
    end: 0xff57,
    pageup: 0xff55,
    pagedown: 0xff56,
    minus: 0x2d,
    equal: 0x3d,
    comma: 0x2c,
    period: 0x2e,
    slash: 0x2f,
};
for (let number = 1; number <= 12; number++) KEYS[`f${number}`] = 0xffbd + number;

const pause = milliseconds =>
    new Promise(done =>
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, milliseconds, () => {
            done();
            return GLib.SOURCE_REMOVE;
        }),
    );

export default class SporeDesktop extends Extension {
    enable() {
        this._bus = Gio.DBusExportedObject.wrapJSObject(INTERFACE, this);
        this._bus.export(Gio.DBus.session, '/dev/spore/Desktop');
    }

    disable() {
        this._bus.unexport();
        this._bus = null;
        this._pointer = null;
        this._keyboard = null;
    }

    Tree() {
        const active = global.workspace_manager.get_active_workspace();
        const windows = global.display.sort_windows_by_stacking(
            global.get_window_actors().map(actor => actor.meta_window),
        );
        const workspaces = new Map();
        // Bottom to top, so that the last window at a point is the one on top.
        for (const window of windows) {
            const workspace = window.get_workspace();
            const name = String((workspace ? workspace.index() : active.index()) + 1);
            if (!workspaces.has(name)) workspaces.set(name, {type: 'workspace', name, nodes: []});
            const {x, y, width, height} = window.get_frame_rect();
            workspaces.get(name).nodes.push({
                type: 'con',
                id: window.get_stable_sequence(),
                pid: Math.max(window.get_pid(), 0),
                name: window.get_title() ?? '',
                app_id: window.get_wm_class() ?? '',
                focused: window === global.display.focus_window,
                visible: !window.minimized && (window.is_on_all_workspaces() || workspace === active),
                rect: {x, y, width, height},
            });
        }
        return JSON.stringify({type: 'root', nodes: [...workspaces.values()]});
    }

    Outputs() {
        const focused = global.display.focus_window?.get_monitor() ?? global.display.get_primary_monitor();
        return JSON.stringify(
            Main.layoutManager.monitors.map(({x, y, width, height}, index) => ({
                name: `monitor-${index}`,
                active: true,
                focused: index === focused,
                rect: {x, y, width, height},
            })),
        );
    }

    async ScreenshotAsync([x, y, width, height], invocation) {
        try {
            const stream = Gio.MemoryOutputStream.new_resizable();
            const shooter = new Shell.Screenshot();
            await new Promise((done, fail) =>
                shooter.screenshot_area(x, y, width, height, stream, (source, result) => {
                    try {
                        done(source.screenshot_area_finish(result));
                    } catch (error) {
                        fail(error);
                    }
                }),
            );
            stream.close(null);
            const png = GLib.base64_encode(stream.steal_as_bytes().get_data());
            invocation.return_value(new GLib.Variant('(s)', [png]));
        } catch (error) {
            invocation.return_dbus_error('dev.spore.Desktop.Failed', String(error.message));
        }
    }

    Move(x, y) {
        this._devices();
        this._pointer.notify_absolute_motion(GLib.get_monotonic_time(), x, y);
    }

    // Buttons 1 and 3 are left and right. 4 to 7 scroll once for each press.
    Button(button, pressed) {
        this._devices();
        const time = GLib.get_monotonic_time();
        const {UP, DOWN, LEFT, RIGHT} = Clutter.ScrollDirection;
        const direction = [UP, DOWN, LEFT, RIGHT][button - 4];
        if (button < 4) {
            this._pointer.notify_button(
                time,
                button,
                pressed ? Clutter.ButtonState.PRESSED : Clutter.ButtonState.RELEASED,
            );
        } else if (pressed && direction !== undefined) {
            this._pointer.notify_discrete_scroll(time, direction, Clutter.ScrollSource.WHEEL);
        }
    }

    Focus(id) {
        const window = global
            .get_window_actors()
            .map(actor => actor.meta_window)
            .find(found => found.get_stable_sequence() === Number(id));
        if (!window) throw new Error('the window is gone');
        Main.activateWindow(window);
    }

    // An app with a text field takes the text from the input method, in any
    // layout. Other apps get key presses, which only reach the characters of
    // the current layout.
    async TypeAsync([text], invocation) {
        try {
            this._devices();
            for (const part of text.split(/([\n\t])/)) {
                if (part === '\n' || part === '\t') {
                    this._press([part === '\n' ? KEYS.enter : KEYS.tab]);
                } else if (part && Main.inputMethod.currentFocus) {
                    Main.inputMethod.commit(part);
                } else {
                    let count = 0;
                    for (const character of part) {
                        this._press([Clutter.unicode_to_keysym(character.codePointAt(0))]);
                        // A long text must not fill the queue of the app.
                        if (++count % 32 === 0) await pause(10);
                    }
                }
                await pause(10);
            }
            invocation.return_value(null);
        } catch (error) {
            invocation.return_dbus_error('dev.spore.Desktop.Failed', String(error.message));
        }
    }

    Key(names) {
        const keys = names.map(name => KEYS[name] ?? (/^[a-z0-9]$/.test(name) ? name.codePointAt(0) : null));
        if (keys.includes(null)) throw new Error('unknown key');
        this._devices();
        this._press(keys);
    }

    // Holds the keys in order and releases them in reverse order.
    _press(keys) {
        for (const key of keys) this._keyboard.notify_keyval(GLib.get_monotonic_time(), key, Clutter.KeyState.PRESSED);
        for (const key of [...keys].reverse())
            this._keyboard.notify_keyval(GLib.get_monotonic_time(), key, Clutter.KeyState.RELEASED);
    }

    _devices() {
        if (this._pointer) return;
        // GNOME 51 removed Clutter.get_default_backend.
        const backend = global.stage.context?.get_backend?.() ?? Clutter.get_default_backend();
        const seat = backend.get_default_seat();
        this._pointer = seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
        this._keyboard = seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
    }
}
