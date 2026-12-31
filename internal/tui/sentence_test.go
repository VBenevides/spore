package tui

import "testing"

func TestSentence(t *testing.T) {
	for _, test := range [][2]string{
		{"", ""},
		{"session is not ready", "Session is not ready."},
		{"usage: /thinking [level|default]", "Usage: /thinking [level|default]"},
		{"/btw must be sent alone; the prompt was retained", "/btw must be sent alone; the prompt was retained."},
		{"Did you mean /tree?", "Did you mean /tree?"},
		{"already punctuated.", "Already punctuated."},
		{`without / or \`, `Without / or \.`},
		{"api_proxy.port is invalid", "api_proxy.port is invalid."},
	} {
		if got := sentence(test[0]); got != test[1] {
			t.Errorf("sentence(%q) = %q, want %q", test[0], got, test[1])
		}
	}
}
