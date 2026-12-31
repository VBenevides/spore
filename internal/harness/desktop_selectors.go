package harness

// The selectors of computer_use. Windows come from Sway. Elements come from the
// accessibility tree, through a Python helper on the host. The model names a
// window or an element by an ID from a list, so it writes no selector itself.

import (
	"context"
	_ "embed"
	"encoding/json/v2"
	"errors"
	"fmt"
	"image"
	"slices"
	"strconv"
	"strings"
)

//go:embed desktop_elements.py
var desktopElementsHelper string

// computerElement is one listed element. The helper finds it again by its path,
// and refuses it when its role or name changed.
type computerElement struct {
	Path     []int  `json:"path"`
	Role     string `json:"role"`
	Name     string `json:"name"`
	Editable bool   `json:"editable"`
}

// computerFound is what an action adds to its answer.
type computerFound struct {
	windows, elements []string
	more              bool
	// at is a point of the window of the action, so the screenshot shows its monitor.
	at *image.Point
}

type swayWindow struct {
	swayNode
	workspace string
}

func (w swayWindow) id() string { return "w" + strconv.Itoa(w.ID) }

func (w swayWindow) center() *image.Point {
	return &image.Point{X: w.Rect.X + w.Rect.Width/2, Y: w.Rect.Y + w.Rect.Height/2}
}

func swayWindows(node swayNode, workspace string) []swayWindow {
	if node.Type == "workspace" {
		workspace = node.Name
	}
	var found []swayWindow
	if node.PID > 0 {
		found = append(found, swayWindow{node, workspace})
	}
	for _, child := range slices.Concat(node.Nodes, node.Floating) {
		found = append(found, swayWindows(child, workspace)...)
	}
	return found
}

func (c *ComputerUse) listWindows(ctx context.Context) (computerFound, error) {
	tree, err := c.tree(ctx)
	if err != nil {
		return computerFound{}, err
	}
	// Without the Spore window the list has no mark, and input stays blocked.
	own, _ := c.ownProcesses(ctx, tree)
	found := computerFound{}
	c.coordinateWindows(tree)
	for _, window := range swayWindows(tree, "") {
		app := window.AppID
		if app == "" {
			app = window.Properties.Class
		}
		line := fmt.Sprintf("%s %s %q workspace %s", window.id(), app, boundedText(window.Name, 120), window.workspace)
		if window.Focused {
			line += " (focused)"
		}
		if own[window.PID] {
			line += " (runs Spore, gets no input)"
		}
		if c.noElements[window.ID] == window.PID {
			line += " (no accessible elements; use coordinates)"
		}
		found.windows = append(found.windows, line)
	}
	return found, nil
}

func findWindow(tree swayNode, id string) (swayWindow, error) {
	windows := swayWindows(tree, "")
	at := slices.IndexFunc(windows, func(w swayWindow) bool { return w.id() == id })
	if at < 0 {
		return swayWindow{}, errors.New("no window " + strconv.Quote(id) + "; use the windows action for the IDs")
	}
	return windows[at], nil
}

func (c *ComputerUse) focusWindow(ctx context.Context, id string) (computerFound, error) {
	tree, err := c.tree(ctx)
	if err != nil {
		return computerFound{}, err
	}
	window, err := findWindow(tree, id)
	if err != nil {
		return computerFound{}, err
	}
	return computerFound{at: window.center()}, c.sway(ctx, "[con_id="+strconv.Itoa(window.ID)+"]", "focus")
}

// elements runs one element operation in a window that does not run Spore.
func (c *ComputerUse) elementHelper(ctx context.Context, id, operation, text string, element computerElement, retry bool) (swayWindow, []computerElement, bool, error) {
	fail := func(err error) (swayWindow, []computerElement, bool, error) { return swayWindow{}, nil, false, err }
	tree, err := c.tree(ctx)
	if err != nil {
		return fail(err)
	}
	window, err := findWindow(tree, id)
	if err != nil {
		return fail(err)
	}
	own, err := c.ownProcesses(ctx, tree)
	if err != nil {
		return fail(err)
	}
	if own[window.PID] {
		return fail(errors.New("that window runs Spore, which gets no input"))
	}
	if operation == "list" {
		if retry {
			delete(c.noElements, window.ID)
		} else if c.noElements[window.ID] == window.PID {
			return fail(errors.New("this window exposes no elements (cached); use screenshot coordinates, or retry_elements=true after accessibility changes"))
		}
	}
	request, err := json.Marshal(struct {
		Operation string `json:"operation"`
		PID       int    `json:"pid"`
		Title     string `json:"title"`
		Text      string `json:"text"`
		Path      []int  `json:"path"`
		Role      string `json:"role"`
		Name      string `json:"name"`
	}{operation, window.PID, window.Name, text, element.Path, element.Role, element.Name})
	if err != nil {
		return fail(err)
	}
	data, err := c.run(ctx, string(request), "python3", "-I", "-c", desktopElementsHelper)
	if err != nil {
		return fail(err)
	}
	var reply struct {
		Error    string            `json:"error"`
		Code     string            `json:"code"`
		Elements []computerElement `json:"elements"`
		More     bool              `json:"more"`
	}
	if err := json.Unmarshal(data, &reply); err != nil {
		return fail(errors.New("the element helper gave no answer"))
	}
	if reply.Error != "" {
		if operation == "list" && reply.Code == "no_elements" {
			if c.noElements == nil {
				c.noElements = map[int]int{}
			}
			c.noElements[window.ID] = window.PID
		}
		return fail(errors.New(reply.Error))
	}
	return window, reply.Elements, reply.More, nil
}

func (c *ComputerUse) listElements(ctx context.Context, id string, retry bool) (computerFound, error) {
	c.listed, c.elements = "", nil
	window, elements, more, err := c.elementHelper(ctx, id, "list", "", computerElement{}, retry)
	if err != nil {
		return computerFound{}, err
	}
	c.listed, c.elements = id, elements
	found := computerFound{more: more, at: window.center()}
	for i, element := range elements {
		line := fmt.Sprintf("e%d %s %q", i+1, element.Role, element.Name)
		if element.Editable {
			line += " (editable)"
		}
		found.elements = append(found.elements, line)
	}
	return found, nil
}

// useElement clicks a listed element, or replaces its text.
func (c *ComputerUse) useElement(ctx context.Context, a computerArguments) (computerFound, error) {
	switch {
	case a.Action != "click" && a.Action != "type":
		return computerFound{}, errors.New("ref works with click and type only")
	case a.X != nil || a.Y != nil:
		return computerFound{}, errors.New("give ref or coordinates, not both")
	case a.Action == "type" && (a.Text == "" || len(a.Text) > 4096):
		return computerFound{}, errors.New("type needs text of at most 4096 bytes")
	}
	number, err := strconv.Atoi(strings.TrimPrefix(a.Ref, "e"))
	if err != nil || number < 1 || number > len(c.elements) {
		return computerFound{}, errors.New("no element " + strconv.Quote(a.Ref) + "; use the elements action for the IDs")
	}
	window, _, _, err := c.elementHelper(ctx, c.listed, a.Action, a.Text, c.elements[number-1], false)
	if err != nil {
		return computerFound{}, err
	}
	return computerFound{at: window.center()}, nil
}

// coordinateWindows reports cached failures and drops closed or replaced windows.
func (c *ComputerUse) coordinateWindows(tree swayNode) []string {
	live := map[int]bool{}
	var found []string
	for _, window := range swayWindows(tree, "") {
		if c.noElements[window.ID] == window.PID {
			live[window.ID] = true
			found = append(found, window.id())
		}
	}
	for id := range c.noElements {
		if !live[id] {
			delete(c.noElements, id)
		}
	}
	return found
}
