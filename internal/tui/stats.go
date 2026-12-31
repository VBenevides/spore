package tui

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
)

func byteSize(bytes uint64) string {
	switch {
	case bytes >= 1<<30:
		return fmt.Sprintf("%.2f GB", float64(bytes)/(1<<30))
	case bytes >= 1<<20:
		return fmt.Sprintf("%.1f MB", float64(bytes)/(1<<20))
	}
	return fmt.Sprintf("%d KiB", bytes/1024)
}

// statsReport is the memory report. Every number comes from the server reply.
func statsReport(value map[string]jsontext.Value) string {
	number := func(key string) uint64 { return snapshotUint(value[key]) }
	server, _ := snapshotObject(value["server"])
	parent, _ := snapshotObject(value["parent"])
	rss, retained, inMemory := number("rss_bytes"), number("retained_bytes"), number("in_memory_bytes")
	// A share of the whole cannot exceed the whole. A load difference can be
	// larger than the current size after a shrink.
	share := func(bytes uint64) string {
		if rss == 0 {
			return ""
		}
		return fmt.Sprintf(" · %.0f%% of RSS", min(100*float64(bytes)/float64(rss), 100))
	}
	client := "unavailable"
	if parent["rss_kib"].Kind() == '0' {
		client = byteSize(snapshotUint(parent["rss_kib"]) * 1024)
	}
	lines := []string{
		"Spore memory",
		fmt.Sprintf("- spore-server: pid %s · %s%s", server["pid"], byteSize(rss), share(retained)),
		fmt.Sprintf("- spore-tui: pid %s · %s", parent["pid"], client),
		fmt.Sprintf("- journal on disk: %s · %d records", byteSize(number("journal_bytes")), number("records")),
		fmt.Sprintf("- parsed records: at least %s in memory · %s serialized", byteSize(inMemory), byteSize(retained)),
	}
	row := func(label, key string, withShare bool) {
		if bytes := number(key); bytes > 0 {
			text := label + byteSize(bytes)
			if withShare {
				text += share(bytes)
			}
			lines = append(lines, text)
		}
	}
	for _, kind := range [][2]string{{"messages", "message_bytes"}, {"tool output", "tool_bytes"}, {"context checkpoints", "checkpoint_bytes"}, {"reasoning", "reasoning_bytes"}, {"usage", "usage_bytes"}, {"other", "other_bytes"}} {
		row("  - "+kind[0]+": ", kind[1], true)
	}
	row("- resident growth at load: ", "records_rss_bytes", true)
	row("- display cache copy: ", "cache_rss_bytes", true)
	row("- peak resident size: ", "peak_rss_bytes", false)
	accounted := max(inMemory, number("records_rss_bytes")) + number("cache_rss_bytes")
	other := rss - min(rss, accounted)
	lines = append(lines, fmt.Sprintf("- runtime, allocator, and free pages: %s%s", byteSize(other), share(other)))
	row("  - live heap: ", "heap_in_use", false)
	row("  - free heap kept by the allocator: ", "heap_free", false)
	lines = append(lines, fmt.Sprintf("- pages: %d", number("pages")))
	return strings.Join(lines, "\n")
}

func statsSummary(value map[string]jsontext.Value) string {
	mib := func(key string) float64 { return float64(snapshotUint(value[key])) / (1 << 20) }
	parent, _ := snapshotObject(value["parent"])
	return fmt.Sprintf("Memory: server %.0f MiB (%.1f MB records) · client %d KiB · journal %.1f MB / %d records · %d pages",
		mib("rss_bytes"), mib("in_memory_bytes"), snapshotUint(parent["rss_kib"]), mib("journal_bytes"),
		snapshotUint(value["records"]), snapshotUint(value["pages"]))
}
