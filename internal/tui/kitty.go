package tui

// Native images with the Kitty graphics protocol. Only bundled pixels and
// decoded attachment pixels enter the protocol.
// Protocol: https://sw.kovidgoyal.net/kitty/graphics-protocol/

import (
	"bytes"
	"context"
	_ "embed"
	"encoding/base64"
	"fmt"
	"hash/fnv"
	"io"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/gdamore/tcell/v2"
)

//go:embed data/greeting-kitty.rgba
var greetingKittyPixels []byte

const (
	greetingImageKey    = "greeting"
	greetingImageID     = 0x53500000
	attachmentImageID   = 0x53510000
	placeholderImageID  = 0x54000000
	kittyChunkBytes     = 4096
	maxPlaceholderCells = 96
)

// NativeImage is one placement of RGBA pixels in terminal cells. The same key
// names the same placement across frames.
type NativeImage struct {
	Key           string
	Area          Rect
	Width, Height int
	RGBA          []byte
}

// The first 96 entries of rowcolumn-diacritics.txt of Kitty. They encode the
// row, column, and high id byte of a placeholder cell.
var diacritics = [maxPlaceholderCells]rune{
	0x305, 0x30d, 0x30e, 0x310, 0x312, 0x33d, 0x33e, 0x33f,
	0x346, 0x34a, 0x34b, 0x34c, 0x350, 0x351, 0x352, 0x357,
	0x35b, 0x363, 0x364, 0x365, 0x366, 0x367, 0x368, 0x369,
	0x36a, 0x36b, 0x36c, 0x36d, 0x36e, 0x36f, 0x483, 0x484,
	0x485, 0x486, 0x487, 0x592, 0x593, 0x594, 0x595, 0x597,
	0x598, 0x599, 0x59c, 0x59d, 0x59e, 0x59f, 0x5a0, 0x5a1,
	0x5a8, 0x5a9, 0x5ab, 0x5ac, 0x5af, 0x5c4, 0x610, 0x611,
	0x612, 0x613, 0x614, 0x615, 0x616, 0x617, 0x657, 0x658,
	0x659, 0x65a, 0x65b, 0x65d, 0x65e, 0x6d6, 0x6d7, 0x6d8,
	0x6d9, 0x6da, 0x6db, 0x6dc, 0x6df, 0x6e0, 0x6e1, 0x6e2,
	0x6e4, 0x6e7, 0x6e8, 0x6eb, 0x6ec, 0x730, 0x732, 0x733,
	0x735, 0x736, 0x73a, 0x73d, 0x73f, 0x740, 0x741, 0x743,
}

func kittyCompatible(term, program string, tmux, kitty bool) bool {
	kitty = kitty || term == "xterm-kitty" || strings.EqualFold(program, "kitty")
	if term == "dumb" {
		return false
	}
	if tmux {
		return kitty
	}
	return !strings.HasPrefix(term, "screen") && !strings.HasPrefix(term, "tmux") &&
		(kitty || term == "xterm-ghostty" || strings.EqualFold(program, "ghostty"))
}

// kittyDetected reports whether native images can work. Inside tmux the pane
// must confirm passthrough.
func kittyDetected() bool {
	if os.Getenv("STY") != "" {
		return false
	}
	tmux := os.Getenv("TMUX") != ""
	if tmux {
		ctx, cancel := context.WithTimeout(context.Background(), time.Second)
		defer cancel()
		out, err := readDesktopEnv(ctx, "tmux", "show-options", "-A", "-p", "-v", "allow-passthrough")
		if value := string(bytes.TrimSpace(out)); err != nil || value != "on" && value != "all" {
			return false
		}
	}
	_, window := os.LookupEnv("KITTY_WINDOW_ID")
	_, process := os.LookupEnv("KITTY_PID")
	return kittyCompatible(os.Getenv("TERM"), os.Getenv("TERM_PROGRAM"), tmux, window || process)
}

type placement struct {
	key                         string
	id                          uint32
	area                        Rect
	width, height               int
	rgba                        []byte
	uploaded, uploading, placed bool
}

// kittyGraphics keeps the placements on screen. Inside tmux the images are
// virtual, and text cells decide where they appear.
type kittyGraphics struct {
	out        io.Writer
	tmux       bool
	pid        int
	next       uint32
	placements []*placement
	err        error
}

func (g *kittyGraphics) command(format string, args ...any) {
	text := fmt.Sprintf(format, args...)
	if g.tmux {
		text = "\x1bPtmux;" + strings.ReplaceAll(text, "\x1b", "\x1b\x1b") + "\x1b\\"
	}
	g.write(text)
}

func (g *kittyGraphics) write(text string) {
	if g.err == nil {
		_, g.err = io.WriteString(g.out, text)
	}
}

func (g *kittyGraphics) id(key string) uint32 {
	if key == greetingImageKey {
		return greetingImageID | uint32(g.pid&0xffff)
	}
	if !g.tmux {
		g.next++
		return attachmentImageID + g.next - 1
	}
	// Panes share the outer terminal, so each process needs its own ids.
	hash := fnv.New32a()
	_, _ = fmt.Fprint(hash, g.pid, key) // A hash write never fails.
	return placeholderImageID | hash.Sum32()&0xffffff
}

func (g *kittyGraphics) upload(p *placement) {
	p.uploaded, p.uploading = true, true
	encoded := base64.StdEncoding.EncodeToString(p.rgba)
	for start := 0; start < len(encoded) && g.err == nil; start += kittyChunkBytes {
		end := min(start+kittyChunkBytes, len(encoded))
		more := 0
		if end < len(encoded) {
			more = 1
		}
		if start == 0 {
			g.command("\x1b_Ga=t,f=32,s=%d,v=%d,i=%d,q=2,m=%d;%s\x1b\\", p.width, p.height, p.id, more, encoded[start:end])
		} else {
			g.command("\x1b_Gq=2,m=%d;%s\x1b\\", more, encoded[start:end])
		}
	}
	p.uploading = g.err != nil
}

func (g *kittyGraphics) place(p *placement, area Rect) {
	p.area, p.placed = area, true
	if g.tmux {
		g.command("\x1b_Ga=p,i=%d,p=1,c=%d,r=%d,C=1,q=2,U=1\x1b\\", p.id, area.Width, area.Height)
		return
	}
	g.write(fmt.Sprintf("\x1b7\x1b[%d;%dH", area.Y+1, area.X+1))
	g.command("\x1b_Ga=p,i=%d,p=1,c=%d,r=%d,C=1,q=2\x1b\\", p.id, area.Width, area.Height)
	g.write("\x1b8")
}

// remove deletes the placement and its pixels. It ends a partial upload first.
func (g *kittyGraphics) remove(p *placement) {
	if p.uploading {
		g.command("\x1b\\\x1b_Gm=0,q=2;\x1b\\")
	}
	if p.uploaded {
		g.command("\x1b_Ga=d,d=I,i=%d,q=2\x1b\\", p.id)
	}
	p.uploaded, p.uploading, p.placed = false, false, false
}

func (g *kittyGraphics) usable(image NativeImage) bool {
	return image.Width > 0 && image.Height > 0 && image.Area.Width > 0 && image.Area.Height > 0 &&
		len(image.RGBA) == image.Width*image.Height*4 &&
		(!g.tmux || image.Area.Width <= maxPlaceholderCells && image.Area.Height <= maxPlaceholderCells)
}

// hide removes the placement and keeps the pixels in the terminal.
func (g *kittyGraphics) hide(p *placement) {
	if p.placed {
		g.command("\x1b_Ga=d,d=i,i=%d,q=2\x1b\\", p.id)
		p.placed = false
	}
}

// show brings the screen in line with the wanted images. An unchanged image at
// the same cells writes nothing, because a new placement flickers.
func (g *kittyGraphics) show(images []NativeImage) error {
	g.err = nil
	seen := map[*placement]bool{}
	for _, image := range images {
		if !g.usable(image) {
			continue
		}
		index := slices.IndexFunc(g.placements, func(p *placement) bool { return p.key == image.Key })
		if index < 0 {
			g.placements = append(g.placements, &placement{key: image.Key, id: g.id(image.Key)})
			index = len(g.placements) - 1
		}
		p := g.placements[index]
		if seen[p] {
			continue
		}
		seen[p] = true
		changed := !p.uploaded || p.uploading || p.width != image.Width || p.height != image.Height ||
			!bytes.Equal(p.rgba, image.RGBA)
		switch {
		case changed:
			g.remove(p)
			p.width, p.height, p.rgba = image.Width, image.Height, image.RGBA
			g.upload(p)
			g.place(p, image.Area)
		case p.area != image.Area || !p.placed:
			g.hide(p)
			g.place(p, image.Area)
		}
	}
	g.placements = slices.DeleteFunc(g.placements, func(p *placement) bool {
		if seen[p] {
			return false
		}
		// The greeting returns when its panel closes, so only hide it.
		if p.key == greetingImageKey && !p.uploading {
			g.hide(p)
			return false
		}
		g.remove(p)
		return g.err == nil
	})
	return g.err
}

// clear deletes every image, as after a resize and before exit.
func (g *kittyGraphics) clear() error {
	g.err = nil
	g.placements = slices.DeleteFunc(g.placements, func(p *placement) bool {
		g.remove(p)
		return g.err == nil
	})
	g.next = 0
	return g.err
}

// stamp puts the placeholder cells of virtual placements on the screen, so that
// normal redraws own every image cell.
func (g *kittyGraphics) stamp(canvas Canvas) {
	if !g.tmux {
		return
	}
	bounds := canvas.Bounds()
	for _, p := range g.placements {
		if !p.placed {
			continue
		}
		color := tcell.NewRGBColor(int32(p.id>>16&0xff), int32(p.id>>8&0xff), int32(p.id&0xff))
		high := diacritics[p.id>>24]
		visible := p.area.Intersect(bounds)
		for y := visible.Y; y < visible.Y+visible.Height; y++ {
			for x := visible.X; x < visible.X+visible.Width; x++ {
				_, style, _ := canvas.Screen.Get(x, y)
				_, background, _ := style.Decompose()
				symbol := string([]rune{0x10eeee, diacritics[y-p.area.Y], diacritics[x-p.area.X], high})
				canvas.Screen.Put(x, y, symbol, tcell.StyleDefault.Foreground(color).Background(background))
			}
		}
	}
}
