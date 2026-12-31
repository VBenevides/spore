package secrets

import (
	"fmt"
	"io"
	"os"
	"strings"
	"sync"
)

// Diagnostic provenance is deliberately coarser than a path or variable name.
// Neither names, values, hashes, nor surrounding text belong in these records.
type source string

const (
	sourceEnvironment source = "environment"
	sourceDotenv      source = "dotenv"
	sourceTemplate    source = "dotenv-template"
	sourcePrivateKey  source = "private-key"
	sourceCredential  source = "credential-file"
	maxDiagnostics           = 128
)

type origin struct {
	id     string // Random, not derived from a value; retained across snapshots.
	source source
	bytes  int
}

type matchDetail struct {
	origin
	form string
}

func (c *collector) rememberSource(kind format) {
	category := sourceCredential
	switch kind {
	case dotenv:
		category = sourceDotenv
	case template:
		category = sourceTemplate
	case privateKey:
		category = sourcePrivateKey
	}
	if c.sources == nil {
		c.sources = map[string]source{}
	}
	for _, values := range []map[string]bool{c.values, c.other} {
		for value := range values {
			if _, exists := c.sources[value]; !exists {
				c.sources[value] = category
			}
		}
	}
}

// redactionLog is shared by all snapshots of a filter. History replay and
// streaming must not produce an unbounded log or an unbounded deduplication set.
type redactionLog struct {
	mu      sync.Mutex
	seen    map[string]bool
	limited bool
	writer  io.Writer // nil uses the existing server stderr diagnostics channel.
}

func (l *redactionLog) record(detail matchDetail, form string, matchedBytes int) {
	l.mu.Lock()
	defer l.mu.Unlock()
	key := detail.id + ":" + form
	if l.limited || l.seen[key] {
		return
	}
	writer := l.writer
	if writer == nil {
		writer = os.Stderr
	}
	if len(l.seen) >= maxDiagnostics {
		_, err := fmt.Fprintln(writer, "Secret redaction: diagnostic limit reached; further matches are still masked.")
		l.limited = err == nil // a notice that was not written is tried again
		return
	}
	if l.seen == nil {
		l.seen = map[string]bool{}
	}
	// All string fields are either random IDs or internal constants, never input.
	// A record that was not written is not marked, so a later match reports it.
	if _, err := fmt.Fprintf(writer, "Secret redaction: rule_id=%s source=%s value_bytes=%d match_bytes=%d form=%s\n",
		detail.id, detail.source, detail.bytes, matchedBytes, form); err == nil {
		l.seen[key] = true
	}
}

// reportRedactions examines only ranges actually replaced by Redact. Internal
// JSON probes and existing replacement markers must not be reported as egress.
func (s Snapshot) reportRedactions(text string, spans []span) {
	m := s.matchers
	if m.log == nil {
		return
	}
	report := func(p *patterns, text, prefix string, positions []span) {
		for i := 0; i < len(text); i++ {
			n := 0
			if p.may(text, i) {
				n = p.match(text[i:])
			}
			if n == 0 {
				continue
			}
			detail := m.details[text[i:i+n]]
			matched := n
			if positions != nil {
				matched = positions[i+n-1].end - positions[i].start
			}
			m.log.record(detail, prefix+detail.form, matched)
		}
	}
	for _, found := range spans {
		piece := text[found.start:found.end]
		report(&m.all, piece, "", nil)
		if strings.Contains(piece, "%") {
			decoded, positions := decode(piece, percentDecoded)
			if decoded != piece {
				report(&m.all, decoded, "url-encoded+", positions)
			}
		}
		if strings.ContainsAny(piece, "\n\r\\") {
			decoded, positions := decode(piece, unwrapped)
			if decoded != piece {
				report(&m.base64, decoded, "wrapped+", positions)
			}
		}
	}
}
