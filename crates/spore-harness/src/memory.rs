//! Bounded memory accounting for `/stats`. Every number comes from this
//! process or from the journal on disk, so the report never guesses.

use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
};

/// Resident set size of one process, in KiB. A missing or unreadable process
/// reports nothing instead of a fabricated number.
pub fn rss_kib(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        return rest
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok());
    }
    None
}

/// Resident set size of one process in bytes. Measured, never estimated.
pub fn rss_bytes(pid: u32) -> Option<u64> {
    rss_kib(pid).map(|kib| kib.saturating_mul(1024))
}

/// Peak resident set size of one process in KiB. The kernel keeps this value for
/// the life of the process, so it never falls.
pub fn peak_rss_kib(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmHWM:") else {
            continue;
        };
        return rest
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok());
    }
    None
}

/// Peak resident set size of one process in bytes.
pub fn peak_rss_bytes(pid: u32) -> Option<u64> {
    peak_rss_kib(pid).map(|kib| kib.saturating_mul(1024))
}

/// Allocator totals in bytes. `in_use` counts arena chunks plus mapped chunks,
/// and `free` counts arena space that glibc keeps for reuse. A large `free` half
/// explains a high resident set with no live owner.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn allocator_totals() -> Option<(u64, u64)> {
    // SAFETY: `mallinfo2` takes no pointer. It reads the allocator counters and
    // changes nothing.
    let info = unsafe { libc::mallinfo2() };
    let in_use = (info.uordblks as u64).saturating_add(info.hblkhd as u64);
    Some((in_use, info.fordblks as u64))
}

/// Allocators without counters report nothing instead of a guess.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn allocator_totals() -> Option<(u64, u64)> {
    None
}

/// Parent process of this one. The TUI spawns the server, so it owns the other
/// half of the instance.
pub fn parent_pid() -> Option<u32> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The command name can contain spaces, so read the fields after its `)`.
    let rest = stat.rsplit_once(and_then_close_paren())?.1;
    rest.split_whitespace().nth(1)?.parse().ok()
}

fn and_then_close_paren() -> char {
    ')'
}

/// Return free heap pages to the operating system. glibc keeps a freed session
/// in its own free lists, so the resident set can stay high after a switch.
/// Allocators without an explicit trim call reclaim on their own.
pub fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `malloc_trim` takes no pointer. It only returns already free
        // heap pages, so no live allocation changes.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}

/// How often a large read may ask for a trim. Scrolling must not trim on every
/// request, because each trim walks the free lists and hands pages back.
const TRIM_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// A trim that runs only when the last one is older than [`TRIM_WINDOW`]. It
/// returns true when this call trimmed. It never trims on a target with no
/// explicit trim call, so the answer matches what the allocator did.
pub fn release_free_memory_throttled(
    last: &std::sync::atomic::AtomicU64,
    now: std::time::Duration,
) -> bool {
    use std::sync::atomic::Ordering;
    let previous = last.load(Ordering::Relaxed);
    if previous != 0 && now.saturating_sub(std::time::Duration::from_nanos(previous)) < TRIM_WINDOW
    {
        return false;
    }
    if last
        .compare_exchange(
            previous,
            now.as_nanos().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
            Ordering::Relaxed,
        )
        .is_err()
    {
        return false;
    }
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        release_free_memory();
        return true;
    }
    false
}

/// Count bytes written through it. Used to size the retained JSON without
/// building another string for every record.
struct Counter(u64);

impl Write for Counter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0 += buffer.len() as u64;
        Ok(buffer.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_bytes(value: &Value) -> u64 {
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).ok();
    counter.0
}

/// JSON length of any value, counted without building the text. A value that
/// cannot serialize reports zero, the same as the buffer it replaces.
pub fn serialized_len<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    let mut counter = Counter(0);
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => usize::try_from(counter.0).unwrap_or(usize::MAX),
        Err(_) => 0,
    }
}

/// Journal, retained records, pages, and this process. The caller adds the
/// other half of the instance.
/// Heap held by one value, as a conservative estimate. A string owns its
/// capacity. A sequence owns its items. A map owns one node per entry, plus the
/// keys and values. The estimate counts the memory a reader can explain, so
/// `/stats` never claims an exact allocator size.
fn value_heap_bytes(value: &Value) -> u64 {
    match value {
        Value::String(text) => text.capacity() as u64,
        Value::Array(items) => {
            (items.capacity() * std::mem::size_of::<Value>()) as u64
                + items.iter().map(value_heap_bytes).sum::<u64>()
        }
        Value::Object(map) => {
            const NODE: u64 = 64;
            (map.len() as u64) * (NODE + std::mem::size_of::<Value>() as u64)
                + map
                    .iter()
                    .map(|(key, entry)| key.capacity() as u64 + value_heap_bytes(entry))
                    .sum::<u64>()
        }
        _ => 0,
    }
}

pub fn report(session: &str, journal: &Path, records: &[Value], pages: usize) -> Value {
    let journal_bytes = std::fs::metadata(journal)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let mut messages = 0u64;
    let mut message_bytes = 0u64;
    let mut reasoning = 0u64;
    let mut reasoning_bytes = 0u64;
    let mut tool = 0u64;
    let mut tool_bytes = 0u64;
    let mut usage = 0u64;
    let mut usage_bytes = 0u64;
    let mut checkpoint_bytes = 0u64;
    let mut other = 0u64;
    let mut other_bytes = 0u64;
    let mut retained = 0u64;
    let mut placeholders = 0u64;
    for record in records {
        // An archived record the model never sees again holds no data. It keeps
        // its place so page identities stay stable, so it is counted alone.
        if crate::sessions::is_placeholder(record) {
            placeholders += 1;
            continue;
        }
        let entry = if record.get("entry").is_some() {
            &record["entry"]
        } else {
            record
        };
        let bytes = serialized_bytes(record);
        retained = retained.saturating_add(bytes);
        match entry["type"].as_str().unwrap_or("") {
            "message" => {
                messages += 1;
                message_bytes = message_bytes.saturating_add(bytes);
            }
            "reasoning" => {
                reasoning += 1;
                reasoning_bytes = reasoning_bytes.saturating_add(bytes);
            }
            "tool_intent" | "tool_outcome" => {
                tool += 1;
                tool_bytes = tool_bytes.saturating_add(bytes);
            }
            "usage" => {
                usage += 1;
                usage_bytes = usage_bytes.saturating_add(bytes);
            }
            "context_checkpoint" | "context_checkpoint_reset" => {
                other += 1;
                checkpoint_bytes = checkpoint_bytes.saturating_add(bytes);
            }
            _ => {
                other += 1;
                other_bytes = other_bytes.saturating_add(bytes);
            }
        }
    }
    let rss = rss_kib(std::process::id()).map(|kib| kib.saturating_mul(1024));
    // Serialized size understates the parsed form by about a factor of two,
    // because every string, array, and map entry has its own allocation.
    let in_memory =
        std::mem::size_of_val(records) as u64 + records.iter().map(value_heap_bytes).sum::<u64>();
    // Everything the process holds beyond the parsed records is runtime, the
    // allocator, and copies made during a request. Report it as one row.
    let untracked = rss.map(|rss| rss.saturating_sub(in_memory));
    // The allocator split separates a live heap from pages it keeps for reuse.
    let (heap_in_use, heap_free) = allocator_totals().unwrap_or((0, 0));
    json!({
        "session_id": session,
        "server": {"pid": std::process::id(), "rss_kib": rss_kib(std::process::id())},
        "parent": {"pid": parent_pid(), "rss_kib": parent_pid().and_then(rss_kib)},
        "journal_bytes": journal_bytes,
        "records": records.len(),
        "retained_bytes": retained,
        "in_memory_bytes": in_memory,
        "messages": messages,
        "message_bytes": message_bytes,
        "reasoning": reasoning,
        "reasoning_bytes": reasoning_bytes,
        "tool_records": tool,
        "tool_bytes": tool_bytes,
        "usage_records": usage,
        "usage_bytes": usage_bytes,
        "checkpoint_bytes": checkpoint_bytes,
        "other_records": other,
        "other_bytes": other_bytes,
        "archived_placeholders": placeholders,
        "rss_bytes": rss,
        "untracked_bytes": untracked,
        "heap_in_use": heap_in_use,
        "heap_free": heap_free,
        "pages": pages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: &str, extra: Value) -> Value {
        let mut entry = json!({"type": kind});
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                entry[key] = value;
            }
        }
        json!({"version": 1, "entry": entry})
    }

    #[test]
    fn the_report_counts_kinds_and_retained_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let journal = directory.path().join("session.jsonl");
        std::fs::write(&journal, "{}\n").unwrap();
        let records = vec![
            record(
                "message",
                json!({"message": {"role": "user", "text": "hello"}}),
            ),
            record("reasoning", json!({"text": "think"})),
            record("tool_intent", json!({})),
            record("tool_outcome", json!({})),
            record("usage", json!({})),
            record("model", json!({})),
        ];
        let report = report("session", &journal, &records, 3);
        assert_eq!(report["records"], 6);
        assert_eq!(report["messages"], 1);
        assert!(report["message_bytes"].as_u64().unwrap() > 5);
        assert_eq!(report["reasoning"], 1);
        assert!(report["reasoning_bytes"].as_u64().unwrap() > 5);
        assert!(report["tool_bytes"].as_u64().unwrap() > 0);
        assert!(report["usage_bytes"].as_u64().unwrap() > 0);
        assert!(report["other_bytes"].as_u64().unwrap() > 0);
        assert!(report["untracked_bytes"].as_u64().is_some());
        assert_eq!(report["tool_records"], 2);
        assert_eq!(report["usage_records"], 1);
        assert_eq!(report["other_records"], 1);
        assert_eq!(report["pages"], 3);
        assert_eq!(report["journal_bytes"], 3);
        assert!(report["retained_bytes"].as_u64().unwrap() > 0);
    }

    #[test]
    fn the_counted_length_matches_the_built_buffer() {
        let empty: Vec<Value> = Vec::new();
        assert_eq!(
            serialized_len(&empty),
            serde_json::to_vec(&empty).unwrap().len()
        );
        assert_eq!(serialized_len(&empty), 2);
        let nested = json!([
            {"role": "user", "text": "héllo \"quoted\"", "images": [{"data": "AAAA"}]},
            {"role": "assistant", "provider_data": [{"type": "reasoning", "encrypted_content": "x".repeat(5000)}]},
        ]);
        assert_eq!(
            serialized_len(&nested),
            serde_json::to_vec(&nested).unwrap().len()
        );
    }

    #[test]
    fn a_value_that_cannot_serialize_counts_zero() {
        // A map with a non-string key has no JSON form.
        let mut map = std::collections::BTreeMap::new();
        map.insert((1, 2), "value");
        assert!(serde_json::to_vec(&map).is_err());
        assert_eq!(serialized_len(&map), 0);
    }

    #[test]
    fn the_in_memory_estimate_counts_strings_and_nested_nodes() {
        let text = "x".repeat(1000);
        let record = json!({
            "version": 1,
            "entry": {"type": "message", "message": {"role": "user", "text": text}}
        });
        let serialized = serde_json::to_string(&record).unwrap().len() as u64;
        let estimate = value_heap_bytes(&record);
        assert!(
            estimate > serialized,
            "the parsed form is larger than its text: {estimate} against {serialized}"
        );
        // The nested string must be counted, not only the outer object.
        assert!(estimate >= 1000, "{estimate}");
        assert_eq!(value_heap_bytes(&Value::Null), 0);
        assert_eq!(value_heap_bytes(&json!(7)), 0);
        assert_eq!(value_heap_bytes(&json!([])), 0);
    }

    #[test]
    fn an_unreadable_process_reports_nothing() {
        assert!(rss_kib(u32::MAX).is_none());
        assert!(parent_pid().is_some());
    }

    #[test]
    fn the_allocator_split_counts_this_live_heap() {
        let live = vec![0u8; 4 * 1024 * 1024];
        let Some((in_use, free)) = allocator_totals() else {
            return;
        };
        assert!(
            in_use >= 4 * 1024 * 1024,
            "a live 4 MiB block must appear in use: {in_use}"
        );
        assert!(free < in_use * 64, "free bytes stay bounded: {free}");
        assert_eq!(live.len(), 4 * 1024 * 1024);
    }

    #[test]
    fn a_throttled_trim_runs_once_per_window() {
        use std::sync::atomic::AtomicU64;
        use std::time::Duration;
        let last = AtomicU64::new(0);
        // The first call is due. Later calls inside the window are not.
        assert!(release_free_memory_throttled(
            &last,
            Duration::from_secs(10)
        ));
        for step in 1..10 {
            assert!(
                !release_free_memory_throttled(
                    &last,
                    Duration::from_secs(10) + Duration::from_millis(step * 100)
                ),
                "a trim ran inside the window at step {step}"
            );
        }
        // After the window it runs again.
        assert!(release_free_memory_throttled(
            &last,
            Duration::from_secs(20)
        ));
    }

    #[test]
    fn a_trim_target_matches_the_build() {
        use std::sync::atomic::AtomicU64;
        use std::time::Duration;
        let last = AtomicU64::new(0);
        let trimmed = release_free_memory_throttled(&last, Duration::from_secs(1));
        // A build with an explicit trim call trims. Any other build reports that
        // it did nothing, so the caller sees the truth.
        assert_eq!(trimmed, cfg!(all(target_os = "linux", target_env = "gnu")));
    }

    #[test]
    fn a_peak_and_a_current_size_come_from_the_same_file() {
        // The peak is at least the current size. A process with no status file
        // reports nothing.
        let pid = std::process::id();
        // Read the current size first. The process may grow between the reads,
        // and the peak only keeps the largest size so far.
        let current = rss_kib(pid).unwrap();
        let current_bytes = rss_bytes(pid).unwrap();
        assert!(peak_rss_kib(pid).unwrap() >= current);
        assert!(peak_rss_bytes(pid).unwrap() >= current_bytes);
        assert!(peak_rss_kib(u32::MAX).is_none());
    }

    #[test]
    fn releasing_free_memory_keeps_live_data_readable() {
        let live: Vec<String> = (0..1024).map(|index| format!("record {index}")).collect();
        release_free_memory();
        assert_eq!(live.len(), 1024);
        assert_eq!(live[1023], "record 1023");
    }
}
