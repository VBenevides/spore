//! Bounded stream helpers. They cap memory before a line can grow.
use crate::ExecutionError;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Read one line and keep at most `limit` bytes. Returns the text and a truncation flag.
/// An over-long line is truncated, then drained to its newline, so memory stays bounded.
pub(crate) async fn read_line_bounded<R>(
    reader: &mut R,
    limit: usize,
) -> Result<Option<(String, bool)>, ExecutionError>
where
    R: AsyncBufRead + Unpin,
{
    let mut collected = Vec::new();
    let mut truncated = false;
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|error| ExecutionError::Failed(error.to_string()))?;
        if available.is_empty() {
            return Ok(finish(&collected, truncated));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if !truncated {
            let room = limit.saturating_sub(collected.len());
            let keep = take.min(room);
            collected.extend_from_slice(&available[..keep]);
            truncated = keep < take;
        }
        reader.consume(take);
        if newline.is_some() {
            return Ok(finish(&collected, truncated));
        }
    }
}

fn finish(collected: &[u8], truncated: bool) -> Option<(String, bool)> {
    if collected.is_empty() && !truncated {
        return None;
    }
    Some((String::from_utf8_lossy(collected).to_string(), truncated))
}

/// Cut `value` at a character boundary. Return true when it cut something.
pub(crate) fn truncate_at_boundary(value: &mut String, limit: usize) -> bool {
    if value.len() <= limit {
        return false;
    }
    let mut cut = limit;
    while cut > 0 && !value.is_char_boundary(cut) {
        cut -= 1;
    }
    value.truncate(cut);
    true
}
