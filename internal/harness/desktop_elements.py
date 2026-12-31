# The element selectors of computer_use. One request comes on stdin and one
# answer goes to stdout. It uses the accessibility tree (AT-SPI) of one window.
import json
import sys

MAX_ELEMENTS = 150
MAX_VISITED = 4000
MAX_DEPTH = 50
STALE = "the window changed; list its elements again"
OFF = ("this window exposes no elements; turn accessibility on and restart the app, "
       "or use screenshot and coordinates")


def answer(value):
    print(json.dumps(value))
    sys.exit(0)


def fail(message):
    reply = {"error": message}
    if message == OFF:
        reply["code"] = "no_elements"
    answer(reply)


def children(node):
    for index in range(min(node.get_child_count(), 500)):
        child = node.get_child_at_index(index)
        if child is not None:
            yield index, child


def describe(node):
    name = node.get_name() or node.get_description() or ""
    return node.get_role_name(), name[:80]


def window(atspi, pid, title):
    frames = [frame
              for _, app in children(atspi.get_desktop(0)) if app.get_process_id() == pid
              for _, frame in children(app)]
    if len(frames) == 1:
        return frames[0]
    named = [frame for frame in frames if frame.get_name() == title]
    if len(named) == 1:
        return named[0]
    fail("cannot tell the windows of this app apart; use screenshot and coordinates" if frames else OFF)


def elements(atspi, root):
    found, visited, stack = [], 0, [(root, [])]
    while stack:
        if visited >= MAX_VISITED or len(found) >= MAX_ELEMENTS:
            return found, True
        node, path = stack.pop()
        visited += 1
        states = node.get_state_set()
        if path and not states.contains(atspi.StateType.SHOWING):
            continue
        editable = states.contains(atspi.StateType.EDITABLE)
        action = node.get_action_iface()
        if path and (editable or action is not None and action.get_n_actions() > 0):
            role, name = describe(node)
            found.append({"path": path, "role": role, "name": name, "editable": editable})
        if len(path) < MAX_DEPTH:
            stack.extend(reversed([(child, path + [index]) for index, child in children(node)]))
    return found, False


def target(root, request):
    node = root
    for index in request["path"]:
        node = node.get_child_at_index(index) if index < node.get_child_count() else None
        if node is None:
            fail(STALE)
    if describe(node) != (request["role"], request["name"]):
        fail(STALE)
    return node


def click(node):
    action = node.get_action_iface()
    count = action.get_n_actions() if action is not None else 0
    names = [(action.get_action_name(index) or "").lower() for index in range(count)]
    best = next((names.index(name) for name in ("click", "press", "activate", "jump", "toggle") if name in names), 0)
    if not count or not action.do_action(best):
        fail("this element cannot be clicked; use screenshot and coordinates")


def enter(node, text):
    field = node.get_editable_text_iface()
    if field is None or not field.set_text_contents(text):
        fail("cannot set the text of this element; click it, then type without ref")


def main():
    request = json.load(sys.stdin)
    try:
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi
    except (ImportError, ValueError):
        fail("element selectors need python-gobject and at-spi2-core")
    Atspi.set_timeout(2000, 5000)
    root = window(Atspi, request["pid"], request["title"])
    if request["operation"] == "list":
        found, more = elements(Atspi, root)
        if not found:
            fail(OFF)
        answer({"elements": found, "more": more})
    node = target(root, request)
    if request["operation"] == "click":
        click(node)
    else:
        enter(node, request["text"])
    answer({})


try:
    main()
except Exception as error:  # libatspi raises for an app that does not answer.
    fail("accessibility failed: " + str(error)[:200])
