package harness

// GNOME gives no program the windows or their places, so there computer_use
// talks to the Spore Shell extension, which the user installs with
// make gnome-extension. The extension answers windows and monitors in the form
// of swaymsg, so only the calls differ.

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json/v2"
	"errors"
	"fmt"
	"image"
	"image/png"
	"strconv"
	"strings"

	"golang.org/x/image/draw"
)

// gnomeCall calls one method of the extension and returns its text answer.
func (c *ComputerUse) gnomeCall(ctx context.Context, method string, arguments ...string) (string, error) {
	// After "--", a negative number is not an option.
	command := append([]string{"--user", "--json=short", "--", "call",
		"org.gnome.Shell", "/dev/spore/Desktop", "dev.spore.Desktop", method}, arguments...)
	data, err := c.run(ctx, "", "busctl", command...)
	if err != nil {
		// GDBus says "does not exist", and other bus libraries say "Unknown".
		if strings.Contains(err.Error(), "does not exist") || strings.Contains(err.Error(), "Unknown") {
			return "", errors.New("on GNOME, computer_use needs the Spore Shell extension: run make gnome-extension in the Spore source, " +
				"log out and in, then run gnome-extensions enable spore-desktop@spore")
		}
		return "", err
	}
	if len(bytes.TrimSpace(data)) == 0 {
		return "", nil
	}
	var reply struct {
		Data []string `json:"data"`
	}
	if err := json.Unmarshal(data, &reply); err != nil {
		return "", errors.New("the Spore Shell extension gave no answer")
	}
	if len(reply.Data) == 0 {
		return "", nil
	}
	return reply.Data[0], nil
}

// gnomeCommand does one of the swaymsg commands of the tool.
func (c *ComputerUse) gnomeCommand(ctx context.Context, command []string) error {
	var method string
	var arguments []string
	switch {
	case len(command) == 6 && command[3] == "set":
		method, arguments = "Move", []string{"ii", command[4], command[5]}
	case len(command) == 5 && strings.HasPrefix(command[4], "button"):
		method, arguments = "Button", []string{"ub", strings.TrimPrefix(command[4], "button"), strconv.FormatBool(command[3] == "press")}
	case len(command) == 2 && command[1] == "focus":
		method, arguments = "Focus", []string{"t", strings.TrimSuffix(strings.TrimPrefix(command[0], "[con_id="), "]")}
	default:
		return fmt.Errorf("GNOME has no command %q", command)
	}
	_, err := c.gnomeCall(ctx, method, arguments...)
	return err
}

// gnomeScreenshot takes one monitor. The extension gives physical pixels, so a
// large picture shrinks here.
func (c *ComputerUse) gnomeScreenshot(ctx context.Context, area swayRect) ([]byte, error) {
	encoded, err := c.gnomeCall(ctx, "Screenshot", "iiii",
		strconv.Itoa(area.X), strconv.Itoa(area.Y), strconv.Itoa(area.Width), strconv.Itoa(area.Height))
	if err != nil {
		return nil, err
	}
	data, err := base64.StdEncoding.DecodeString(encoded)
	if err != nil {
		return nil, errors.New("the screenshot is not a PNG image")
	}
	return shrinkPNG(data, computerImageEdge)
}

// shrinkPNG limits the longest side of a picture.
func shrinkPNG(data []byte, edge int) ([]byte, error) {
	size, err := png.DecodeConfig(bytes.NewReader(data))
	if err != nil || size.Width > 32768 || size.Height > 32768 {
		return nil, errors.New("the screenshot is not a PNG image")
	}
	longest := max(size.Width, size.Height)
	if longest <= edge {
		return data, nil
	}
	source, err := png.Decode(bytes.NewReader(data))
	if err != nil {
		return nil, errors.New("the screenshot is not a PNG image")
	}
	small := image.NewRGBA(image.Rect(0, 0, max(1, size.Width*edge/longest), max(1, size.Height*edge/longest)))
	draw.CatmullRom.Scale(small, small.Bounds(), source, source.Bounds(), draw.Src, nil)
	var out bytes.Buffer
	err = png.Encode(&out, small)
	return out.Bytes(), err
}
