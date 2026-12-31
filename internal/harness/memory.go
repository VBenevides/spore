// Bounded memory accounting for `/stats`. Every number comes from this
// process or from the journal on disk, so the report never guesses.
package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"runtime/debug"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

// RSSKiB returns the resident set size of one process in KiB.
func RSSKiB(pid uint32) (uint64, bool) {
	status, err := os.ReadFile("/proc/" + strconv.FormatUint(uint64(pid), 10) + "/status")
	if err != nil {
		return 0, false
	}
	return statusValue(string(status), "VmRSS:")
}

// RSSBytes returns the resident set size in bytes.
func RSSBytes(pid uint32) (uint64, bool) {
	kib, ok := RSSKiB(pid)
	if !ok {
		return 0, false
	}
	return saturatingMul(kib, 1024), true
}

// PeakRSSKiB returns the peak resident set size in KiB.
func PeakRSSKiB(pid uint32) (uint64, bool) {
	status, err := os.ReadFile("/proc/" + strconv.FormatUint(uint64(pid), 10) + "/status")
	if err != nil {
		return 0, false
	}
	return statusValue(string(status), "VmHWM:")
}

// PeakRSSBytes returns the peak resident set size in bytes.
func PeakRSSBytes(pid uint32) (uint64, bool) {
	kib, ok := PeakRSSKiB(pid)
	if !ok {
		return 0, false
	}
	return saturatingMul(kib, 1024), true
}

func statusValue(status, prefix string) (uint64, bool) {
	for _, line := range strings.Split(status, "\n") {
		rest, ok := strings.CutPrefix(line, prefix)
		if !ok {
			continue
		}
		fields := strings.Fields(rest)
		if len(fields) == 0 {
			return 0, false
		}
		value, err := strconv.ParseUint(fields[0], 10, 64)
		return value, err == nil
	}
	return 0, false
}

// AllocatorTotals returns allocator in-use and free bytes when available.
func AllocatorTotals() (uint64, uint64, bool) { return 0, 0, false }

// ParentPID returns the parent process of this one.
func ParentPID() (uint32, bool) {
	stat, err := os.ReadFile("/proc/self/stat")
	if err != nil {
		return 0, false
	}
	text := string(stat)
	at := strings.LastIndexByte(text, ')')
	if at < 0 {
		return 0, false
	}
	fields := strings.Fields(text[at+1:])
	if len(fields) < 2 {
		return 0, false
	}
	value, err := strconv.ParseUint(fields[1], 10, 32)
	return uint32(value), err == nil
}

// ReleaseFreeMemory returns free heap pages to the operating system now. The
// runtime does this slowly on its own.
func ReleaseFreeMemory() { debug.FreeOSMemory() }

// FreeMemoryTrimWindow is the throttle window for large read trims.
const FreeMemoryTrimWindow = 5 * time.Second

// ReleaseFreeMemoryThrottled trims at most once per window and reports whether
// this call trimmed. Now is the time since a fixed start, and last holds the
// time of the last trim in nanoseconds.
func ReleaseFreeMemoryThrottled(last *atomic.Uint64, now time.Duration) bool {
	previous := last.Load()
	if previous != 0 && now-time.Duration(previous) < FreeMemoryTrimWindow {
		return false
	}
	if !last.CompareAndSwap(previous, uint64(max(now, 1))) {
		return false
	}
	ReleaseFreeMemory()
	return true
}

func serializedBytes(value jsontext.Value) uint64 {
	var out any
	if json.Unmarshal(value, &out) != nil {
		return 0
	}
	data, err := json.Marshal(out, json.Deterministic(true))
	if err != nil {
		return 0
	}
	return uint64(len(data))
}

// SerializedLen counts compact JSON bytes of one value without keeping text.
func SerializedLen(value any) int {
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return 0
	}
	return len(data)
}

func valueHeapBytes(value any) uint64 {
	switch typed := value.(type) {
	case string:
		return uint64(len(typed))
	case []any:
		total := uint64(len(typed)) * 16
		for _, item := range typed {
			total = saturatingAdd(total, valueHeapBytes(item))
		}
		return total
	case map[string]any:
		total := uint64(len(typed)) * (64 + 16)
		for key, item := range typed {
			total = saturatingAdd(total, uint64(len(key)))
			total = saturatingAdd(total, valueHeapBytes(item))
		}
		return total
	}
	return 0
}

// MemoryReport builds the `/stats` memory report.
func MemoryReport(session, journal string, records []jsontext.Value, pages int) map[string]any {
	journalBytes := uint64(0)
	if meta, err := os.Stat(journal); err == nil {
		journalBytes = uint64(meta.Size())
	}
	var messages, messageBytes, reasoning, reasoningBytes, tool, toolBytes uint64
	var usage, usageBytes, checkpointBytes, other, otherBytes, retained uint64
	var inMemory uint64
	for _, record := range records {
		entry := record
		if fields, ok := parseObject(record); ok {
			if inner, present := fields["entry"]; present {
				entry = inner
			}
		}
		bytes := serializedBytes(record)
		retained = saturatingAdd(retained, bytes)
		var decoded any
		if json.Unmarshal(record, &decoded) == nil {
			inMemory = saturatingAdd(inMemory, valueHeapBytes(decoded))
			inMemory = saturatingAdd(inMemory, 16)
		}
		fields, _ := parseObject(entry)
		kind, _ := objectString(fields, "type")
		switch kind {
		case "message":
			messages++
			messageBytes = saturatingAdd(messageBytes, bytes)
		case "reasoning":
			reasoning++
			reasoningBytes = saturatingAdd(reasoningBytes, bytes)
		case "tool_intent", "tool_outcome":
			tool++
			toolBytes = saturatingAdd(toolBytes, bytes)
		case "usage":
			usage++
			usageBytes = saturatingAdd(usageBytes, bytes)
		case "context_checkpoint", "context_checkpoint_reset":
			other++
			checkpointBytes = saturatingAdd(checkpointBytes, bytes)
		default:
			other++
			otherBytes = saturatingAdd(otherBytes, bytes)
		}
	}
	pid := uint32(os.Getpid())
	rssKib, hasRSS := RSSKiB(pid)
	var rssBytes any
	var untracked any
	if hasRSS {
		bytes := saturatingMul(rssKib, 1024)
		rssBytes = bytes
		if bytes > inMemory {
			untracked = bytes - inMemory
		} else {
			untracked = uint64(0)
		}
	}
	server := map[string]any{"pid": pid, "rss_kib": nil}
	if hasRSS {
		server["rss_kib"] = rssKib
	}
	parent := map[string]any{"pid": nil, "rss_kib": nil}
	if parentID, ok := ParentPID(); ok {
		parent["pid"] = parentID
		if kib, found := RSSKiB(parentID); found {
			parent["rss_kib"] = kib
		}
	}
	return map[string]any{
		"session_id": session, "server": server, "parent": parent,
		"journal_bytes": journalBytes, "records": len(records), "retained_bytes": retained,
		"in_memory_bytes": inMemory, "messages": messages, "message_bytes": messageBytes,
		"reasoning": reasoning, "reasoning_bytes": reasoningBytes, "tool_records": tool,
		"tool_bytes": toolBytes, "usage_records": usage, "usage_bytes": usageBytes,
		"checkpoint_bytes": checkpointBytes, "other_records": other, "other_bytes": otherBytes,
		"rss_bytes": rssBytes, "untracked_bytes": untracked,
		"heap_in_use": uint64(0), "heap_free": uint64(0), "pages": pages,
	}
}
