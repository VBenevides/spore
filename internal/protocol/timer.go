package protocol

import (
	"fmt"
	"strconv"
	"strings"
)

// TimerTokens counts the tokens of one finished request.
type TimerTokens struct {
	// OutputTokens never counts tool results.
	OutputTokens uint64
	// ContextDelta is zero when one end of the measurement is unknown.
	ContextDelta int64
}

// CompactTokens writes 12, 1.2k, 15k, 1.5M, or 1.2B.
func CompactTokens(value uint64) string {
	for _, unit := range []struct {
		size   uint64
		suffix string
	}{{1_000_000_000, "B"}, {1_000_000, "M"}, {1_000, "k"}} {
		if value < unit.size {
			continue
		}
		if value%unit.size == 0 {
			return strconv.FormatUint(value/unit.size, 10) + unit.suffix
		}
		return strconv.FormatFloat(float64(value)/float64(unit.size), 'f', 1, 64) + unit.suffix
	}
	return strconv.FormatUint(value, 10)
}

// FormatElapsed writes 00h 01m 45s.
func FormatElapsed(elapsedMS uint64) string {
	seconds := elapsedMS / 1000
	return fmt.Sprintf("%02dh %02dm %02ds", seconds/3600, seconds/60%60, seconds%60)
}

// Summary returns the token text. It is empty when nothing is worth showing.
func (t TimerTokens) Summary() string {
	var parts []string
	if t.OutputTokens > 0 {
		parts = append(parts, CompactTokens(t.OutputTokens)+" output tokens")
	}
	if t.ContextDelta != 0 {
		sign, size := "+", uint64(t.ContextDelta)
		if t.ContextDelta < 0 {
			sign, size = "-", uint64(-t.ContextDelta)
		}
		parts = append(parts, "("+sign+CompactTokens(size)+" context tokens)")
	}
	return strings.Join(parts, " ")
}

// TimerBody is the one-line timer text.
func TimerBody(elapsedMS uint64, tokens TimerTokens) string {
	elapsed := "Elapsed - " + FormatElapsed(elapsedMS)
	if summary := tokens.Summary(); summary != "" {
		return elapsed + " · " + summary
	}
	return elapsed
}
