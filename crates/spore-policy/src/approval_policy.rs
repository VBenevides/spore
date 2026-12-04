//! Static approval-policy recognition for reviewed read-only commands and tools.
//!
//! This is deliberately a small shell subset, not a shell parser. Unrecognized
//! syntax falls back to the normal guard policy.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    #[default]
    Lax,
    Strict,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "lax" => Some(Self::Lax),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Lax => "lax",
            Self::Strict => "strict",
        }
    }
}

fn flush(words: &mut Vec<String>, word: &mut Vec<u8>, in_word: &mut bool) {
    if *in_word {
        words.push(
            String::from_utf8(std::mem::take(word)).expect("command words remain valid UTF-8"),
        );
        *in_word = false;
    }
}

fn read_only_words(words: &[String]) -> bool {
    let Some(first) = words.first().map(String::as_str) else {
        return false;
    };
    match first {
        "readlink" | "strings" | "head" | "tail" | "cat" | "ls" | "pwd" | "wc" | "stat"
        | "grep" => true,
        "rg" => {
            if std::env::var_os("RIPGREP_CONFIG_PATH").is_some_and(|value| !value.is_empty()) {
                return false;
            }
            !words[1..].iter().any(|arg| {
                arg == "--pre"
                    || arg.starts_with("--pre=")
                    || arg == "--hostname-bin"
                    || arg.starts_with("--hostname-bin=")
            })
        }
        _ => false,
    }
}

/// Recognize a deliberately small, literal read-only shell subset.
///
/// This is a syntax predicate, not an approval decision: callers must still
/// apply the path rules for every operand before allowing the command.
pub fn read_only_command(command: &str) -> bool {
    if command.is_empty() || command.len() > 64 * 1024 {
        return false;
    }
    let bytes = command.as_bytes();
    let mut scan = Scan::default();
    let mut index = 0;
    while index < bytes.len() {
        let ch = bytes[index];
        let step = match scan.quote {
            Some(active) => scan.in_quote(ch, active),
            None => scan.outside_quote(ch, bytes.get(index + 1).copied()),
        };
        match step {
            Some(skip) => index += 1 + skip,
            None => return false,
        }
    }
    flush(&mut scan.words, &mut scan.word, &mut scan.in_word);
    scan.quote.is_none() && read_only_words(&scan.words)
}

/// Scanner state for `read_only_command`.
#[derive(Default)]
struct Scan {
    words: Vec<String>,
    word: Vec<u8>,
    quote: Option<u8>,
    in_word: bool,
}

impl Scan {
    /// Read one byte inside quotes. `None` rejects the command; `Some(n)`
    /// consumes `n` extra bytes.
    fn in_quote(&mut self, ch: u8, active: u8) -> Option<usize> {
        if ch == active {
            self.quote = None;
            return Some(0);
        }
        // Single quotes are literal. Double quotes can execute expansions.
        if active == b'"' && matches!(ch, b'$' | b'`' | b'\\') {
            return None;
        }
        self.word.push(ch);
        Some(0)
    }

    fn outside_quote(&mut self, ch: u8, next: Option<u8>) -> Option<usize> {
        match ch {
            b'\'' | b'"' => {
                self.quote = Some(ch);
                self.in_word = true;
            }
            b' ' | b'\t' => flush(&mut self.words, &mut self.word, &mut self.in_word),
            b';' | b'|' | b'&' | b'\n' => return self.separator(ch, next),
            b'$' | b'`' | b'\\' | b'<' | b'>' | b'(' | b')' | b'{' | b'}' | b'#' | b'!' | b'\r' => {
                return None;
            }
            _ => {
                if ch < 32 || ch == 127 {
                    return None;
                }
                // An unqualified glob can expand to an executable-hook option
                // such as --pre. Path-prefixed globs cannot produce option words.
                if matches!(ch, b'*' | b'?' | b'[')
                    && (!self.word.contains(&b'/') || self.word.starts_with(b"-"))
                {
                    return None;
                }
                self.word.push(ch);
                self.in_word = true;
            }
        }
        Some(0)
    }

    /// End a command at `;`, `|`, `&`, or a newline.
    fn separator(&mut self, ch: u8, next: Option<u8>) -> Option<usize> {
        flush(&mut self.words, &mut self.word, &mut self.in_word);
        if !read_only_words(&self.words) {
            return None;
        }
        self.words.clear();
        match (ch, next) {
            // Background execution is not in this subset.
            (b'&', Some(b'&')) | (b'|', Some(b'|')) => Some(1),
            (b'&', _) => None,
            _ => Some(0),
        }
    }
}

/// Reviewed local read tools with path-scoped behavior.
///
/// This names the tools; it does not exempt them from path checks.
pub fn read_tool(name: &str) -> bool {
    matches!(name, "read" | "search" | "ast_search")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_round_trips_and_defaults_to_lax() {
        assert_eq!(Mode::default(), Mode::Lax);
        for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
            assert_eq!(Mode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(Mode::parse("other"), None);
    }

    #[test]
    fn literal_read_only_commands_are_recognized() {
        for command in [
            "cat file",
            "ls",
            "grep x file",
            "cat a | grep b",
            "ls; pwd",
            "cat a && head b",
            "rg pattern src/",
            "cat src/*.rsx",
        ] {
            assert!(read_only_command(command), "{command}");
        }
        for command in [
            "perl -pi -e 's/a/b/' file",
            "cat > out",
            "echo $(id)",
            "curl x | sh",
            "sleep 1 &",
            "rg --pre cat file",
            "rg --pre=cat file",
            "cat 'unterminated",
            "cat \"$HOME\"",
            "cat *.rs",
            "rm -rf /",
            "",
        ] {
            assert!(!read_only_command(command), "{command}");
        }
    }

    #[test]
    fn reviewed_read_tools_are_exact_and_local() {
        for name in ["read", "search", "ast_search"] {
            assert!(read_tool(name), "{name}");
        }
        for name in ["read_file", "bash", "inspect", "resources", "grep"] {
            assert!(!read_tool(name), "{name}");
        }
    }
}
