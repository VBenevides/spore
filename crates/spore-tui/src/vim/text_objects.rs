//! Character ranges for the composer's bounded Vim text objects.

pub(super) fn range(
    text: &[char],
    cursor: usize,
    object: char,
    around: bool,
    count: usize,
) -> Option<(usize, usize)> {
    match object {
        'w' | 'W' => word(text, cursor, object == 'W', around, count),
        '\'' | '"' | '`' if count == 1 => quote(text, cursor, object, around),
        '(' | ')' | 'b' => pair(text, cursor, '(', ')', around, count),
        '[' | ']' => pair(text, cursor, '[', ']', around, count),
        '{' | '}' | 'B' => pair(text, cursor, '{', '}', around, count),
        _ => None,
    }
}

fn word(
    text: &[char],
    cursor: usize,
    big: bool,
    around: bool,
    count: usize,
) -> Option<(usize, usize)> {
    let kind = |c: char| {
        if big {
            u8::from(!c.is_whitespace())
        } else {
            super::class(c)
        }
    };
    let current = kind(*text.get(cursor)?);
    let mut start = cursor;
    while start > 0 && kind(text[start - 1]) == current {
        start -= 1;
    }
    let mut end = cursor + 1;
    while end < text.len() && kind(text[end]) == current {
        end += 1;
    }
    // Each additional object includes the whitespace between words.
    for _ in 1..count {
        while end < text.len() && text[end].is_whitespace() {
            end += 1;
        }
        if end == text.len() {
            break;
        }
        let next = kind(text[end]);
        while end < text.len() && kind(text[end]) == next {
            end += 1;
        }
    }
    if around && current == 0 && end < text.len() {
        let next = kind(text[end]);
        while end < text.len() && kind(text[end]) == next {
            end += 1;
        }
        return Some((start, end));
    }
    if around {
        let before = end;
        while end < text.len() && text[end].is_whitespace() {
            end += 1;
        }
        if end == before {
            while start > 0 && text[start - 1].is_whitespace() {
                start -= 1;
            }
        }
    }
    Some((start, end))
}

fn quote(text: &[char], cursor: usize, delimiter: char, around: bool) -> Option<(usize, usize)> {
    let line_start = text[..cursor.min(text.len())]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |i| i + 1);
    let line_end = text
        .iter()
        .enumerate()
        .skip(cursor)
        .find(|(_, c)| **c == '\n')
        .map_or(text.len(), |(i, _)| i);
    let mut opening = None;
    let mut escaped = false;
    for (index, c) in text.iter().enumerate().take(line_end).skip(line_start) {
        if escaped {
            escaped = false;
            continue;
        }
        if *c == '\\' {
            escaped = true;
            continue;
        }
        if *c != delimiter {
            continue;
        }
        if let Some(start) = opening.take() {
            // Like Vim, allow a quoted object ahead of the caret on this line.
            if cursor <= index {
                return Some(if around {
                    (start, index + 1)
                } else {
                    (start + 1, index)
                });
            }
        } else {
            opening = Some(index);
        }
    }
    None
}

fn pair(
    text: &[char],
    cursor: usize,
    opening: char,
    closing: char,
    around: bool,
    count: usize,
) -> Option<(usize, usize)> {
    let mut stack = Vec::new();
    let mut remaining = count;
    let mut escaped = false;
    for (index, c) in text.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if *c == '\\' {
            escaped = true;
            continue;
        }
        if *c == opening {
            stack.push(index);
        } else if *c == closing
            && let Some(start) = stack.pop()
            && start <= cursor
            && cursor <= index
        {
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                return Some(if around {
                    (start, index + 1)
                } else {
                    (start + 1, index)
                });
            }
        }
    }
    None
}
