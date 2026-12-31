package tui

// Image attachments of the next prompt. Clipboard and external files are copied
// into a private directory. Workspace files keep a relative label.

import (
	"bytes"
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"image"
	"image/jpeg"
	"image/png"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	xdraw "golang.org/x/image/draw"
	_ "golang.org/x/image/webp"
)

const (
	maxImageBytes       = 8 << 20
	maxClipboardImage   = 32 << 20
	maxDecodeDimension  = 16384
	maxDecodeBytes      = 256 << 20
	downscaleSide       = 2048
	attachmentPathBytes = 512
)

const imageDecodeError = "clipboard image could not be decoded; use PNG, JPEG, or WebP"

// attach handles "/attach". An empty path clears the pending images.
func (a *app) attach(path string) error {
	s := a.state
	switch {
	case path == "":
		s.CommandNote(fmt.Sprintf("Cleared %d pending attachment(s).", len(a.attachments)))
		a.attachments = nil
		return nil
	case len(path) > attachmentPathBytes || strings.ContainsAny(path, "\x00\n"):
		return errors.New("attachment path is invalid")
	}
	if slices.Contains(a.attachments, path) {
		s.CommandNote("Attachment is already pending.")
		return nil
	}
	if err := a.addAttachment(path); err != nil {
		return err
	}
	// The marker replaces the command in the composer.
	a.replacement = fmt.Sprintf("[Image %d] ", len(a.attachments))
	s.CommandNote(fmt.Sprintf("Attachment pending: %s (%d of %d).", path, len(a.attachments), maxAttachments))
	return nil
}

func (a *app) addAttachment(reference string) error {
	if len(a.attachments) >= maxAttachments {
		return fmt.Errorf("at most %d attachments are allowed for one message", maxAttachments)
	}
	if !slices.Contains(a.attachments, reference) {
		a.attachments = append(a.attachments, reference)
	}
	return nil
}

// syncAttachments detaches each image whose marker left the composer.
func (a *app) syncAttachments() {
	if len(a.attachments) == 0 {
		return
	}
	text := a.editor.Text()
	var kept []string
	for index, reference := range a.attachments {
		if strings.Contains(text, fmt.Sprintf("[Image %d]", index+1)) {
			kept = append(kept, reference)
		}
	}
	a.attachments = kept
}

// attached adds a marker for a new image and reports the result.
func (a *app) attached(before int, label string, err error) {
	if err != nil {
		a.noteError(err)
		return
	}
	if len(a.attachments) > before {
		a.editor.InsertAttachmentMarker(len(a.attachments))
	}
	a.note("Image attached: " + label)
}

// pasteIntoComposer attaches a pasted image path, or inserts the text.
func (a *app) pasteIntoComposer(text string) {
	if workspace, ok := snapshotString(a.state.Snapshot["workspace"]); ok {
		before := len(a.attachments)
		label, err := a.attachPastedPath(text, workspace)
		if label != "" || err != nil {
			a.attached(before, label, err)
			return
		}
	}
	if err := a.editor.InsertPaste(text); err != nil {
		a.noteError(err)
	}
}

// attachPastedPath attaches a pasted image path. An empty label without an
// error means that the paste is ordinary text.
func (a *app) attachPastedPath(text, workspace string) (string, error) {
	value := strings.TrimSpace(text)
	value = strings.TrimPrefix(value, "file://")
	value = strings.TrimPrefix(value, "@")
	if len(value) > 1 && value[0] == '"' && value[len(value)-1] == '"' {
		value = value[1 : len(value)-1]
	}
	value = strings.TrimSpace(value)
	if value == "" || strings.ContainsAny(value, "\n\r\x00") {
		return "", nil
	}
	switch strings.ToLower(filepath.Ext(value)) {
	case ".png", ".jpg", ".jpeg", ".webp":
	case ".gif", ".bmp":
		return "", errors.New("GIF/BMP images are not supported; convert to PNG, JPEG, or WebP")
	default:
		return "", nil
	}
	info, err := os.Stat(value)
	if err != nil {
		return "", nil
	}
	if !info.Mode().IsRegular() || info.Size() > maxImageBytes {
		return "", errors.New("image must be a regular file no larger than 8 MiB")
	}
	root, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		return "", errors.New("workspace is unavailable for image attachment")
	}
	canonical, err := filepath.EvalSymlinks(value)
	if err == nil {
		canonical, err = filepath.Abs(canonical)
	}
	if err != nil {
		return "", errors.New("image path could not be resolved")
	}
	data, err := readImageFile(canonical)
	if err != nil {
		return "", errors.New("image could not be read")
	}
	if imageExtension(data) == "" {
		return "", errors.New("file does not contain a supported image")
	}
	inside := func(base, path string) (string, bool) {
		relative, err := filepath.Rel(base, path)
		return filepath.ToSlash(relative), err == nil && relative != "." && filepath.IsLocal(relative)
	}
	// The real location decides. The pasted spelling gives the nicer label.
	if relative, ok := inside(root, canonical); ok {
		lexical := value
		if !filepath.IsAbs(lexical) && !strings.HasPrefix(lexical, workspace) {
			lexical = filepath.Join(workspace, lexical)
		}
		if label, ok := inside(workspace, lexical); ok {
			relative = label
		}
		return relative, a.addAttachment(relative)
	}
	return a.attachImageBytes(data, root)
}

func readImageFile(path string) ([]byte, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer closeQuietly(file)
	return io.ReadAll(io.LimitReader(file, maxImageBytes))
}

// attachImageBytes saves image bytes in the session image directory, or below
// the workspace without one.
func (a *app) attachImageBytes(data []byte, workspace string) (string, error) {
	extension := imageExtension(data)
	if extension == "" {
		return "", errors.New("clipboard does not contain a supported image")
	}
	data, extension, err := prepareImage(data, extension)
	if err != nil {
		return "", err
	}
	if directory, ok := a.state.SessionImagesDir(); ok {
		reference, err := saveSessionImage(data, extension, directory, a.state.Session())
		if err != nil {
			return "", err
		}
		return reference, a.addAttachment(reference)
	}
	root, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		return "", errors.New("workspace is unavailable for image attachment")
	}
	directory := filepath.Join(root, ".spore", "attachments")
	for _, path := range []string{filepath.Dir(directory), directory} {
		if err := privateImageDirectory(path); err != nil {
			return "", err
		}
	}
	stamp := time.Now().UnixNano()
	for attempt := range 32 {
		name := fmt.Sprintf("pasted-%d.%s", stamp, extension)
		if attempt > 0 {
			name = fmt.Sprintf("pasted-%d-%d.%s", stamp, attempt, extension)
		}
		err := createImage(filepath.Join(directory, name), data)
		if errors.Is(err, fs.ErrExist) {
			continue
		}
		if err != nil {
			return "", errors.New("image could not be saved")
		}
		return name, a.addAttachment(".spore/attachments/" + name)
	}
	return "", errors.New("image attachment name could not be allocated")
}

func saveSessionImage(data []byte, extension, directory, session string) (string, error) {
	for _, path := range []string{filepath.Dir(directory), directory} {
		if err := privateImageDirectory(path); err != nil {
			return "", err
		}
	}
	name := fmt.Sprintf("%x.%s", sha256.Sum256(data), extension)
	path := filepath.Join(directory, name)
	switch err := createImage(path, data); {
	case errors.Is(err, fs.ErrExist):
		info, err := os.Lstat(path)
		if err != nil {
			return "", errors.New("existing session image could not be read")
		}
		if !info.Mode().IsRegular() || info.Size() != int64(len(data)) {
			return "", errors.New("existing session image is not a safe identical file")
		}
		existing, err := os.ReadFile(path)
		if err != nil || !bytes.Equal(existing, data) {
			return "", errors.New("existing session image does not match its content address")
		}
	case err != nil:
		return "", errors.New("image could not be saved")
	}
	return "spore-session://" + session + "/" + name, nil
}

// createImage writes a new owner-only file. It refuses any existing path.
func createImage(path string, data []byte) error {
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	_, err = file.Write(data)
	return errors.Join(err, file.Close())
}

// privateImageDirectory creates or tightens a real owner-only directory.
func privateImageDirectory(path string) error {
	info, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		if err := os.MkdirAll(path, 0o700); err != nil {
			return errors.New("cannot create the session image directory")
		}
		info, err = os.Lstat(path)
	}
	if err != nil {
		return errors.New("session image directory is unavailable")
	}
	if !info.IsDir() {
		return errors.New("session image path is not a real directory")
	}
	if info.Mode().Perm()&0o077 != 0 {
		if err := os.Chmod(path, 0o700); err != nil {
			return errors.New("session image directory could not be secured")
		}
	}
	return nil
}

func imageExtension(data []byte) string {
	switch {
	case bytes.HasPrefix(data, []byte("\x89PNG\r\n\x1a\n")):
		return "png"
	case bytes.HasPrefix(data, []byte("\xff\xd8\xff")):
		return "jpg"
	case len(data) >= 12 && bytes.HasPrefix(data, []byte("RIFF")) && string(data[8:12]) == "WEBP":
		return "webp"
	}
	return ""
}

func scaledDimensions(width, height, longest int) (int, int) {
	if width >= height {
		scaled := min(longest, width)
		return scaled, max(1, height*scaled/max(1, width))
	}
	scaled := min(longest, height)
	return max(1, width*scaled/max(1, height)), scaled
}

// prepareImage keeps bytes that fit the cap. It shrinks a larger image with
// bounded decode dimensions and memory.
func prepareImage(data []byte, extension string) ([]byte, string, error) {
	if len(data) <= maxImageBytes {
		return data, extension, nil
	}
	config, _, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || config.Width <= 0 || config.Height <= 0 || config.Width > maxDecodeDimension ||
		config.Height > maxDecodeDimension || config.Width*config.Height > maxDecodeBytes/4 {
		return nil, "", errors.New(imageDecodeError)
	}
	decoded, _, err := image.Decode(bytes.NewReader(data))
	if err != nil {
		return nil, "", errors.New(imageDecodeError)
	}
	for _, side := range []int{downscaleSide, 1536, 1024} {
		width, height := scaledDimensions(config.Width, config.Height, side)
		resized := image.NewRGBA(image.Rect(0, 0, width, height))
		xdraw.ApproxBiLinear.Scale(resized, resized.Bounds(), decoded, decoded.Bounds(), xdraw.Src, nil)
		var out bytes.Buffer
		if png.Encode(&out, resized) == nil && out.Len() <= maxImageBytes {
			return out.Bytes(), "png", nil
		}
		out.Reset()
		if jpeg.Encode(&out, resized, &jpeg.Options{Quality: 82}) == nil && out.Len() <= maxImageBytes {
			return out.Bytes(), "jpg", nil
		}
	}
	return nil, "", errors.New("image is too large to attach even after shrinking")
}

// desktopReader returns at most limit+1 bytes of one program output.
type desktopReader func(ctx context.Context, limit int, name string, args ...string) ([]byte, error)

func readDesktop(ctx context.Context, limit int, name string, args ...string) ([]byte, error) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	command := exec.CommandContext(ctx, name, args...)
	command.Env = desktopEnvironment()
	command.WaitDelay = time.Second
	out, err := command.StdoutPipe()
	if err != nil {
		return nil, err
	}
	if err := command.Start(); err != nil {
		return nil, err
	}
	data, err := io.ReadAll(io.LimitReader(out, int64(limit)+1))
	if len(data) > limit {
		cancel()
		_ = command.Wait()
		return data, nil
	}
	return data, errors.Join(err, command.Wait())
}

// readDesktopEnv returns the output of a program that needs the tmux socket.
func readDesktopEnv(ctx context.Context, name string, args ...string) ([]byte, error) {
	command := exec.CommandContext(ctx, name, args...)
	command.Env = append(desktopEnvironment(), "TMUX="+os.Getenv("TMUX"), "TMUX_PANE="+os.Getenv("TMUX_PANE"))
	command.WaitDelay = time.Second
	return command.Output()
}

// clipboardImage returns the image of the clipboard, if it holds one.
func clipboardImage(read desktopReader) ([]byte, error) {
	programs := [][]string{{"pngpaste", "-"}}
	if runtime.GOOS != "darwin" {
		programs = nil
		for _, kind := range []string{"image/png", "image/jpeg", "image/webp"} {
			programs = append(programs, []string{"wl-paste", "--type", kind})
		}
		for _, kind := range []string{"image/png", "image/jpeg", "image/webp"} {
			programs = append(programs, []string{"xclip", "-selection", "clipboard", "-t", kind, "-o"})
		}
	}
	var tooLarge bool
	for _, program := range programs {
		ctx, cancel := context.WithTimeout(context.Background(), clipboardTimeout)
		data, err := read(ctx, maxClipboardImage, program[0], program[1:]...)
		cancel()
		switch {
		case err != nil || len(data) == 0:
		case len(data) > maxClipboardImage:
			tooLarge = true
		default:
			return data, nil
		}
	}
	if tooLarge {
		return nil, errors.New("clipboard image is too large to read (over 32 MiB). Copy a smaller image")
	}
	return nil, nil
}

// clipboardText returns at most 256 KiB of clipboard text.
func clipboardText(read desktopReader) string {
	programs := [][]string{{"pbpaste", "-Prefer", "txt"}}
	if runtime.GOOS != "darwin" {
		programs = [][]string{{"wl-paste", "--no-newline"}, {"xclip", "-selection", "clipboard", "-o"}, {"xsel", "--clipboard", "--output"}}
	}
	for _, program := range programs {
		ctx, cancel := context.WithTimeout(context.Background(), clipboardTimeout)
		data, err := read(ctx, clipboardSelectionBytes, program[0], program[1:]...)
		cancel()
		if err != nil || len(data) == 0 {
			continue
		}
		data = data[:min(len(data), clipboardSelectionBytes)]
		for len(data) > 0 && !utf8.Valid(data[max(0, len(data)-utf8.UTFMax):]) {
			data = data[:len(data)-1]
		}
		text := strings.ToValidUTF8(string(data), string(unicode.ReplacementChar))
		return strings.TrimSuffix(strings.TrimSuffix(text, "\n"), "\r")
	}
	return ""
}

func pasteShortcut(key Key) bool {
	return key.Ctrl() && !key.Alt() && (key.IsChar('v') || key.IsChar('V'))
}

// pasteClipboard handles Ctrl+V. It reports false when no field accepts text.
func (a *app) pasteClipboard() bool {
	s := a.state
	menu := a.picker != nil || a.login != nil || a.permissions != nil || a.settings != nil
	switch {
	case s.Approval != nil || a.confirm != nil:
		return false
	case a.menuOpen() && !menu:
		return false
	case !a.menuOpen() && s.Question != nil && !s.Question.IsEditing():
		return false
	}
	if a.pasting {
		a.note("Clipboard read is already running.")
		return true
	}
	a.pasting = true
	// A late result must not land in another input or session.
	target := func() [3]any { return [3]any{a.editor.Revision(), s.Session(), s.Question} }
	before, read := target(), a.read
	composer := !menu && s.Question == nil
	a.later(func() func() {
		var data []byte
		var err error
		if composer {
			data, err = clipboardImage(read)
		}
		text := ""
		if data == nil && err == nil {
			text = clipboardText(read)
		}
		return func() {
			a.pasting = false
			switch {
			case target() != before:
				a.note("Clipboard result discarded because the input or session changed. Paste again.")
			case err != nil:
				a.noteError(err)
			case data != nil:
				if workspace, ok := snapshotString(s.Snapshot["workspace"]); ok {
					count := len(a.attachments)
					label, err := a.attachImageBytes(data, workspace)
					a.attached(count, label, err)
				}
			case text == "":
				a.note("Nothing in the clipboard.")
			default:
				a.pasted(text)
			}
		}
	})
	return true
}
