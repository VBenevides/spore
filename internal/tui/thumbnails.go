package tui

// Bounded half-block thumbnails of image attachments. A cell shows two pixels:
// the upper half block takes the foreground and the background takes the lower.

import (
	"bytes"
	"fmt"
	"image"
	"io"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode"

	"github.com/gdamore/tcell/v2"
	xdraw "golang.org/x/image/draw"
)

const (
	thumbnailRows     = 10
	thumbnailColumns  = 96
	thumbnailEntries  = 256
	thumbnailDecode   = 64 << 20
	sessionImageLabel = "spore-session://"
)

// decodeSlot allows one decode at a time, which bounds the decode memory.
var decodeSlot = make(chan struct{}, 1)

type thumbnailKey struct {
	path          string
	size, changed int64
	columns, rows int
	background    tcell.Color
	native        bool
}

// thumbnail holds fallback cells and, when supported, native image pixels.
type thumbnail struct {
	lines         []ViewLine
	width, height int
	rgba          []byte
}

const thumbnailPixelBytes = 16 << 20

// imageStore caches thumbnails. Only the UI loop reads or writes it, and a
// decode runs through later.
type imageStore struct {
	later   func(work func() func())
	entries map[thumbnailKey]*thumbnail
	// native adds high-resolution pixels over the half-block fallback.
	native bool
	bytes  int
	// generation changes when a decode finishes, so that blocks render again.
	generation uint64
}

// imagePlace names the directories that attachment labels resolve below.
type imagePlace struct{ workspace, session string }

// thumbnail returns the rows of an image. A pending decode has blank rows of
// the final size. A missing or unsafe image returns nil.
func (store *imageStore) thumbnail(place imagePlace, label string, columns, rows int, background tcell.Color) *thumbnail {
	if store == nil {
		return nil
	}
	path, ok := resolveImage(place, label)
	if !ok {
		return nil
	}
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() || info.Size() > maxImageBytes {
		return nil
	}
	key := thumbnailKey{path, info.Size(), info.ModTime().UnixNano(), min(max(columns, 1), 256), min(max(rows, 1), 32), background, store.native}
	if entry := store.entries[key]; entry != nil {
		return entry
	}
	directory := place.workspace
	if strings.HasPrefix(label, sessionImageLabel) {
		directory = place.session
	}
	width, height, ok := imageSize(path, directory)
	if !ok {
		return nil
	}
	cellColumns, cellRows, ok := cellSize(width, height, key.columns, key.rows)
	if !ok {
		return nil
	}
	if store.entries == nil || len(store.entries) >= thumbnailEntries || store.bytes > thumbnailPixelBytes {
		store.entries, store.bytes = map[thumbnailKey]*thumbnail{}, 0
	}
	native := store.native
	pixelColumns, pixelRows := min(cellColumns, width), min(cellRows*2, max(height, 2))
	if native {
		pixelColumns, pixelRows = pixelTarget(cellColumns, cellRows, width, height)
	} else {
		cellColumns, cellRows = pixelColumns, (pixelRows+1)/2
	}
	entry := &thumbnail{}
	blank := PlainViewLine(strings.Repeat(" ", cellColumns), tcell.StyleDefault)
	for range cellRows {
		entry.lines = append(entry.lines, blank)
	}
	store.entries[key] = entry
	store.later(func() func() {
		decodeSlot <- struct{}{}
		defer func() { <-decodeSlot }()
		small := scaledImage(path, directory, pixelColumns, pixelRows)
		var lines []ViewLine
		if small != nil {
			fallback := small
			if native {
				// Keep visible cells when a native placement is clipped or the
				// terminal does not display its graphics commands.
				fallback = image.NewNRGBA(image.Rect(0, 0, cellColumns, cellRows*2))
				xdraw.ApproxBiLinear.Scale(fallback, fallback.Bounds(), small, small.Bounds(), xdraw.Src, nil)
			}
			lines = halfBlocks(fallback, background)
		}
		return func() {
			entry.lines = lines
			if small != nil && native {
				entry.width, entry.height, entry.rgba = pixelColumns, pixelRows, small.Pix
				store.bytes += len(small.Pix)
			}
			store.generation++
		}
	})
	return entry
}

// pixelTarget fits the source into about 8 by 16 pixels for each cell.
func pixelTarget(columns, rows, width, height int) (int, int) {
	maxWidth, maxHeight := min(columns*8, downscaleSide), min(rows*16, downscaleSide)
	scale := min(float64(maxWidth)/float64(width), float64(maxHeight)/float64(height))
	fit := func(side, limit int) int { return min(max(int(math.Round(float64(side)*scale)), 1), limit) }
	return fit(width, maxWidth), fit(height, maxHeight)
}

// resolveImage accepts workspace-relative labels and images of this session.
// Journals never store host paths, so absolute labels are refused.
func resolveImage(place imagePlace, label string) (string, bool) {
	if label == "" || len(label) > 1024 || strings.ContainsFunc(label, unicode.IsControl) {
		return "", false
	}
	if rest, found := strings.CutPrefix(label, sessionImageLabel); found {
		session, name, _ := strings.Cut(rest, "/")
		if place.session == "" || session != filepath.Base(filepath.Dir(place.session)) || !validSessionID(session) ||
			name == "" || len(name) > 128 || strings.HasPrefix(name, ".") || strings.ContainsRune(name, filepath.Separator) {
			return "", false
		}
		return filepath.Join(place.session, name), true
	}
	if place.workspace == "" || filepath.IsAbs(label) || slices.Contains(strings.Split(filepath.ToSlash(label), "/"), "..") {
		return "", false
	}
	return filepath.Join(place.workspace, label), true
}

// openPreviewImage confines both header and background reads to their root,
// even if a directory becomes a symlink between layout and decode.
func openPreviewImage(path, directory string) (*os.File, error) {
	name, err := filepath.Rel(directory, path)
	if err != nil || !filepath.IsLocal(name) {
		return nil, os.ErrPermission
	}
	root, err := os.OpenRoot(directory)
	if err != nil {
		return nil, err
	}
	defer closeQuietly(root)
	file, err := root.Open(name)
	if err != nil {
		return nil, err
	}
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Size() > maxImageBytes {
		closeQuietly(file)
		return nil, os.ErrInvalid
	}
	return file, nil
}

// imageSize reads the header alone.
func imageSize(path, directory string) (int, int, bool) {
	file, err := openPreviewImage(path, directory)
	if err != nil {
		return 0, 0, false
	}
	defer closeQuietly(file)
	config, _, err := image.DecodeConfig(file)
	if err != nil || config.Width <= 0 || config.Height <= 0 || config.Width > thumbnailDecode/4/config.Height {
		return 0, 0, false
	}
	return config.Width, config.Height, true
}

// cellSize keeps the aspect ratio inside the box. An image that collapses below
// four columns is refused, so that the caption stays readable.
func cellSize(width, height, columns, rows int) (int, int, bool) {
	ratio := float64(width) / float64(height)
	cellWidth := float64(columns)
	cellHeight := math.Ceil(cellWidth / ratio / 2)
	if cellHeight > float64(rows) {
		cellHeight = float64(rows)
		cellWidth = math.Ceil(cellHeight * 2 * ratio)
	}
	return int(cellWidth), int(cellHeight), cellWidth >= 4
}

func readImage(path, directory string) (image.Image, bool) {
	file, err := openPreviewImage(path, directory)
	if err != nil {
		return nil, false
	}
	defer closeQuietly(file)
	data, err := io.ReadAll(io.LimitReader(file, maxImageBytes+1))
	if err != nil || len(data) > maxImageBytes {
		return nil, false
	}
	// A file can change after layout. Recheck the allocation bound before decode.
	config, _, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || config.Width <= 0 || config.Height <= 0 || config.Width > thumbnailDecode/4/config.Height {
		return nil, false
	}
	decoded, _, err := image.Decode(bytes.NewReader(data))
	return decoded, err == nil
}

func scaledImage(path, directory string, width, height int) *image.NRGBA {
	decoded, ok := readImage(path, directory)
	if !ok {
		return nil
	}
	small := image.NewNRGBA(image.Rect(0, 0, width, height))
	xdraw.CatmullRom.Scale(small, small.Bounds(), decoded, decoded.Bounds(), xdraw.Src, nil)
	return small
}

func halfBlocks(small *image.NRGBA, background tcell.Color) []ViewLine {
	columns, pixelRows := small.Rect.Dx(), small.Rect.Dy()
	red, green, blue := background.RGB()
	under := [3]int32{max(0, red), max(0, green), max(0, blue)}
	blend := func(x, y int) tcell.Color {
		pixel := small.NRGBAAt(x, y)
		mix := func(top uint8, bottom int32) int32 {
			return (int32(top)*int32(pixel.A) + bottom*(255-int32(pixel.A))) / 255
		}
		return tcell.NewRGBColor(mix(pixel.R, under[0]), mix(pixel.G, under[1]), mix(pixel.B, under[2]))
	}
	var lines []ViewLine
	for y := 0; y < pixelRows; y += 2 {
		line := make(ViewLine, columns)
		for x := range columns {
			style := tcell.StyleDefault.Foreground(blend(x, y)).Background(blend(x, min(y+1, pixelRows-1)))
			line[x] = ViewSpan{"▀", style}
		}
		lines = append(lines, line)
	}
	return lines
}

func (s *ClientState) imagePlace() imagePlace {
	workspace, _ := snapshotString(s.Snapshot["workspace"])
	session, _ := s.SessionImagesDir()
	return imagePlace{workspace, session}
}

// drawPendingImage previews the newest pending attachment above the composer,
// so that a paste is visible before the prompt is sent.
func (a *app) drawPendingImage(area Rect, theme Theme) {
	a.canvas.Clear(area, theme.Surface())
	if area.Width <= 0 || area.Height <= 0 || len(a.attachments) == 0 {
		return
	}
	label := a.attachments[len(a.attachments)-1]
	row := area.Y
	if a.state.Images.native || !theme.ASCII && theme.Mode != ColorNone {
		a.drawPendingRows(area, label, theme, &row)
	}
	caption := fmt.Sprintf("[Image %d] %s · %d pending", len(a.attachments), filepath.Base(label), len(a.attachments))
	a.canvas.drawPatched(area.X, row, area.Width, PlainViewLine(displayText(caption), theme.Style(TokenMuted)))
}

func (a *app) drawPendingRows(area Rect, label string, theme Theme, row *int) {
	image := a.state.Images.thumbnail(a.state.imagePlace(), label, min(area.Width, 64),
		min(area.Height-1, thumbnailRows), theme.Color(TokenSurface))
	if image == nil || len(image.lines) == 0 {
		return
	}
	rows := min(len(image.lines), area.Height-1)
	for _, line := range image.lines[:rows] {
		a.canvas.drawPatched(area.X, *row, area.Width, line)
		*row++
	}
	if image.rgba != nil && rows == len(image.lines) {
		a.state.NativeImages = append(a.state.NativeImages, NativeImage{
			Key:   fmt.Sprintf("%s:%dx%d", label, image.width, image.height),
			Area:  Rect{area.X, area.Y, ViewLineWidth(image.lines[0]), rows},
			Width: image.width, Height: image.height, RGBA: image.rgba,
		})
	}
}
