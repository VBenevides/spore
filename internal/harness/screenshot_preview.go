package harness

import (
	"crypto/sha256"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
)

// BrowserUseDirectory holds the working files of browser_use in the workspace.
const BrowserUseDirectory = ".agent-work/browser-use"

// placeScreenshot moves a screenshot command into BrowserUseDirectory. The path
// of the model gives only the name, and an existing file gets a number. Files
// older than the download limit are removed.
func placeScreenshot(workspace string, command jsontext.Value) (jsontext.Value, error) {
	root, err := os.OpenRoot(workspace)
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(root)
	// A link could send the screenshots, and the removal, to another folder.
	for _, folder := range []string{filepath.Dir(BrowserUseDirectory), BrowserUseDirectory} {
		if err := root.Mkdir(folder, 0o700); err != nil && !errors.Is(err, fs.ErrExist) {
			return nil, err
		}
		if info, err := root.Lstat(folder); err != nil || !info.IsDir() {
			return nil, fmt.Errorf("%s is not a directory", folder)
		}
	}
	_, _ = PruneDownloads(filepath.Join(workspace, BrowserUseDirectory))
	path, _ := stringMember(members(command), "path")
	name := filepath.Base(path)
	name = strings.Trim(strings.TrimSuffix(name, filepath.Ext(name)), "./")
	if name = strings.ToValidUTF8(name[:min(len(name), 100)], ""); name == "" {
		name = "screenshot"
	}
	target := BrowserUseDirectory + "/" + name + ".png"
	for number := 1; ; number++ {
		if _, err := root.Lstat(target); errors.Is(err, fs.ErrNotExist) {
			break
		} else if err != nil {
			return nil, err
		}
		target = fmt.Sprintf("%s/%s-%d.png", BrowserUseDirectory, name, number)
	}
	placed := members(command)
	placed["path"] = jsontext.Value(mustJSON(target))
	return protocol.Encode(placed)
}

// askForView adds the file for a picture of the page to a command. Without a
// usable folder the command runs without a picture.
func askForView(workspace string, command jsontext.Value) jsontext.Value {
	placed, err := placeScreenshot(workspace, jsontext.Value(`{"command":"screenshot","path":"view.png"}`))
	if err != nil {
		fmt.Fprintln(os.Stderr, "spore: no picture of the page:", err)
		return command
	}
	viewed := members(command)
	viewed["view"] = members(placed)["path"]
	encoded, err := protocol.Encode(viewed)
	if err != nil {
		return command
	}
	return encoded
}

// keepScreenshot makes a new picture of the page the screen of the tool, and
// copies it into the images of the session, so that its tool card can show it.
// It returns the label of the copy, or nothing: a missing picture does not fail
// the command.
func (b *BrowserUse) keepScreenshot(command, answer jsontext.Value) string {
	name, _ := stringMember(members(command), "command")
	path, view := stringMember(members(command), "view")
	if !view {
		if name != "screenshot" || string(members(answer)["ok"]) != "true" {
			return ""
		}
		path, _ = stringMember(members(command), "path")
	}
	session := ""
	if b.sessionID != nil {
		session = b.sessionID()
	}
	part, err := LoadAttachment(b.config, session, path)
	// The file of a picture that was not asked for by name is not kept.
	if view {
		if root, rootErr := os.OpenRoot(b.config.Workspace); rootErr == nil {
			_ = root.Remove(path)
			_ = root.Close()
		}
	}
	if err != nil || part.MediaType != "image/png" {
		fmt.Fprintln(os.Stderr, "spore: no picture of the page:", err)
		return ""
	}
	label := ""
	if data, err := part.Bytes(); err == nil && b.sessionID != nil {
		if label, err = storeSessionImage(b.config, session, data); err != nil {
			fmt.Fprintln(os.Stderr, "spore: no preview of the screenshot:", err)
		} else {
			part.Source = &label
		}
	}
	b.screen.Store(&part)
	return label
}

// storeSessionImage keeps one PNG with the other session images, so that
// PruneSessionImages removes it by the same age and size limits.
func storeSessionImage(config *Config, session string, data []byte) (string, error) {
	if !validSessionID(session) {
		return "", errors.New("the session identifier is invalid")
	}
	images := filepath.Join(config.SessionsDir(), session, "images")
	if err := os.MkdirAll(images, 0o700); err != nil {
		return "", err
	}
	for _, directory := range []string{filepath.Dir(images), images} {
		if err := privateDirectory(directory); err != nil {
			return "", err
		}
	}
	// A rename never leaves half an image and never follows a link.
	file, err := os.CreateTemp(images, ".preview-*")
	if err != nil {
		return "", err
	}
	defer cleanup.Remove(file.Name())
	_, err = file.Write(data)
	if err := errors.Join(err, file.Close()); err != nil {
		return "", err
	}
	name := fmt.Sprintf("%x.png", sha256.Sum256(data))
	if err := os.Rename(file.Name(), filepath.Join(images, name)); err != nil {
		return "", err
	}
	return SessionImagePrefix + session + "/" + name, nil
}
