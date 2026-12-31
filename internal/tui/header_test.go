package tui

import (
	"strings"
	"testing"
)

func TestHeaderLabelsAndMarkers(t *testing.T) {
	theme := NewTheme(ColorTrueColor, false)
	index := uint(12)
	for _, item := range []struct {
		detached, favorite bool
		archived           *bool
		suffix             string
	}{
		{false, false, nil, ""},
		{true, false, nil, " - [DETACHED]"},
		{false, true, nil, " - FAVORITE"},
		{false, false, boolPtr(false), ""},
		{false, false, boolPtr(true), " - ARCHIVED"},
		{true, true, nil, " - [DETACHED] - FAVORITE"},
		{true, false, boolPtr(true), " - [DETACHED] - ARCHIVED"},
		{true, true, boolPtr(true), " - [DETACHED] - FAVORITE - ARCHIVED"},
	} {
		page := &Pager{Index: &index, Total: 9999, Detached: item.detached, Favorite: item.favorite, Archived: item.archived}
		expected := "Page 13/9999" + item.suffix
		if got := HeaderLine(page, theme).Text(); got != expected {
			t.Fatal(got, expected)
		}
	}
	if got := HeaderLine(nil, theme).Text(); got != "Page 0/0" {
		t.Fatal(got)
	}
}

func boolPtr(value bool) *bool { return &value }

func TestHeaderHintsFitWithoutDisplacingMarkers(t *testing.T) {
	page := &Pager{Favorite: true, Archived: boolPtr(true)}
	for _, ascii := range []bool{false, true} {
		for _, mode := range []ColorMode{ColorTrueColor, ColorNone} {
			theme := NewTheme(mode, ascii)
			wide := HeaderLineAt(page, theme, 200).Text()
			for _, label := range []string{"FAVORITE", "ARCHIVED", "Alt+End", "Ctrl+Alt+", "Ctrl+Home/End", "/h/l"} {
				if !strings.Contains(wide, label) {
					t.Fatal("missing hint label", label, wide)
				}
			}
			if ascii {
				if !strings.Contains(wide, "Alt+Left/Right/h/l") || strings.Contains(wide, "←") {
					t.Fatal("ascii hint", wide)
				}
			}
			for _, width := range []int{40, 60, 80} {
				narrow := HeaderLineAt(page, theme, width)
				if narrow.Text() != HeaderLine(page, theme).Text() {
					t.Fatal("hint displaced markers", width, narrow.Text())
				}
				if ViewLineWidth(narrow) > width {
					t.Fatal("header exceeded width", width, ViewLineWidth(narrow))
				}
			}
		}
	}
}

func TestHeaderDetachedOriginAndUnregisteredMarkers(t *testing.T) {
	theme := NewTheme(ColorTrueColor, false)
	index := uint(99)
	page := &Pager{
		Index: &index, Total: 101,
		DetachedPages: []DetachedPage{{Session: "side-session", Origin: 99, OriginTotal: 101, Ordinal: 1}},
	}
	if got := HeaderLine(page, theme).Text(); got != "Page 100/101" {
		t.Fatal("main page changed by registry", got)
	}
	zero := uint(0)
	session := "side-session"
	detached := &Pager{
		Index: &zero, Total: 3, Detached: true, MainTotal: 9999, ViewDetached: &session,
		DetachedPages: []DetachedPage{{Session: "side-session", Index: uintPointer(1), Total: 2, Origin: 12, OriginTotal: 9999, Ordinal: 1}},
	}
	if got := HeaderLine(detached, theme).Text(); got != "Page 13/9999 - Detached [1]" {
		t.Fatal(got)
	}
	detached.MainTotal = 10001
	if got := HeaderLine(detached, theme).Text(); got != "Page 13/10001 - Detached [1]" {
		t.Fatal(got)
	}
	unknown := "unknown-session"
	detached.ViewDetached = &unknown
	if got := HeaderLine(detached, theme).Text(); got != "Page 1/3 - [DETACHED]" {
		t.Fatal(got)
	}
}
