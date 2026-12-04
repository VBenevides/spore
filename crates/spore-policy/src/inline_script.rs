//! Recognize inline `python -c` scripts whose file targets are all literal.
//!
//! This is a deliberately small lexical check, not a Python parser. It accepts
//! a script only when every path the script can reach is a string literal that
//! the caller then resolves against the workspace rules. Anything the check
//! cannot prove, such as dynamic strings, imports outside a short list, or
//! introspection, returns `None` so the guard keeps asking.

/// Modules that cannot start processes, open sockets, or change directories.
const MODULES: &[&str] = &[
    "json",
    "re",
    "pathlib",
    "textwrap",
    "collections",
    "datetime",
    "math",
    "itertools",
];

/// Names that build strings, reach other modules, or leave the literal paths.
const DENIED: &[&str] = &[
    "eval",
    "exec",
    "compile",
    "getattr",
    "setattr",
    "delattr",
    "globals",
    "locals",
    "vars",
    "input",
    "breakpoint",
    "os",
    "sys",
    "subprocess",
    "socket",
    "shutil",
    "io",
    "builtins",
    "importlib",
    "ctypes",
    "opener",
    "resolve",
    "absolute",
    "expanduser",
    "home",
    "cwd",
    "parents",
    "parent",
    "glob",
    "rglob",
    "iterdir",
    "walk",
    "scandir",
    "listdir",
    "joinpath",
    "with_name",
    "with_stem",
    "with_suffix",
    "symlink_to",
    "hardlink_to",
    "link_to",
    "chr",
    "bytes",
    "bytearray",
    "memoryview",
    "format",
    "join",
    "PosixPath",
    "PurePath",
    "PurePosixPath",
    "WindowsPath",
    "PureWindowsPath",
];

/// Calls whose arguments name a path. Every argument must be a literal.
const SINKS: &[&str] = &["open", "Path", "replace", "rename"];

#[derive(Debug, PartialEq)]
enum Token {
    Ident(String),
    Literal(String),
    Punct(char),
    Newline,
}

fn escape(next: char) -> Option<char> {
    match next {
        'n' => Some('\n'),
        't' => Some('\t'),
        'r' => Some('\r'),
        '\\' | '\'' | '"' => Some(next),
        _ => None,
    }
}

/// Read the quoted literal that starts at `index`. Prefixed and triple-quoted
/// strings are refused. Returns the value and the index after the closing quote.
fn string_literal(chars: &[char], start: usize) -> Option<(String, usize)> {
    let quote = chars[start];
    // A prefix such as f, b, r, or u changes how the literal reads.
    if start > 0 && (chars[start - 1].is_alphanumeric() || chars[start - 1] == '_') {
        return None;
    }
    if chars.get(start + 1) == Some(&quote) && chars.get(start + 2) == Some(&quote) {
        return None;
    }
    let mut value = String::new();
    let mut index = start + 1;
    loop {
        let character = *chars.get(index)?;
        index += 1;
        match character {
            c if c == quote => return Some((value, index)),
            '\n' => return None,
            '\\' => {
                value.push(escape(*chars.get(index)?)?);
                index += 1;
            }
            c => value.push(c),
        }
    }
}

fn tokenize(script: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = script.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        match current {
            '\n' | ';' => {
                tokens.push(Token::Newline);
                index += 1;
            }
            '#' => {
                while index < chars.len() && chars[index] != '\n' {
                    index += 1;
                }
            }
            '\'' | '"' => {
                let (value, next) = string_literal(&chars, index)?;
                tokens.push(Token::Literal(value));
                index = next;
            }
            '\\' | '/' => return None,
            c if c.is_whitespace() => index += 1,
            c if c.is_alphanumeric() || c == '_' => {
                let start = index;
                while index < chars.len() && (chars[index].is_alphanumeric() || chars[index] == '_')
                {
                    index += 1;
                }
                tokens.push(Token::Ident(chars[start..index].iter().collect()));
            }
            c => {
                tokens.push(Token::Punct(c));
                index += 1;
            }
        }
    }
    Some(tokens)
}

fn module_allowed(name: &str) -> bool {
    MODULES.contains(&name)
}

/// Read `a.b.c` starting at `index`. Returns the root name and the next index.
fn dotted(tokens: &[Token], mut index: usize) -> Option<(&str, usize)> {
    let Token::Ident(root) = tokens.get(index)? else {
        return None;
    };
    index += 1;
    while tokens.get(index) == Some(&Token::Punct('.')) {
        if !matches!(tokens.get(index + 1), Some(Token::Ident(_))) {
            return None;
        }
        index += 2;
    }
    Some((root, index))
}

/// Check `import a, b` after the keyword. Aliases are not allowed.
fn plain_import(tokens: &[Token], mut index: usize) -> Option<usize> {
    loop {
        let (root, next) = dotted(tokens, index)?;
        if !module_allowed(root) {
            return None;
        }
        index = next;
        if tokens.get(index) == Some(&Token::Punct(',')) {
            index += 1;
        } else {
            return Some(index);
        }
    }
}

/// Check `from a import b` after the keyword. Aliases are not allowed.
fn from_import(tokens: &[Token], index: usize) -> Option<usize> {
    let (root, mut index) = dotted(tokens, index)?;
    if !module_allowed(root) || tokens.get(index) != Some(&Token::Ident("import".into())) {
        return None;
    }
    index += 1;
    while let Some(token) = tokens.get(index) {
        match token {
            Token::Newline => break,
            Token::Ident(name) if name == "as" => return None,
            Token::Ident(_) | Token::Punct(',' | '(' | ')' | '*') => index += 1,
            _ => return None,
        }
    }
    Some(index)
}

/// Read the argument list that starts at `open`. Every value is a literal. A
/// keyword argument is allowed only when `keywords` is set.
fn literal_arguments(
    tokens: &[Token],
    open: usize,
    keywords: bool,
    paths: &mut Vec<String>,
) -> Option<usize> {
    if tokens.get(open) != Some(&Token::Punct('(')) {
        return None;
    }
    let mut index = open + 1;
    let mut first = true;
    loop {
        match tokens.get(index)? {
            Token::Punct(')') if !first => return Some(index + 1),
            Token::Literal(value) => {
                paths.push(value.clone());
                index += 1;
            }
            Token::Ident(_)
                if keywords
                    && !first
                    && tokens.get(index + 1) == Some(&Token::Punct('='))
                    && matches!(tokens.get(index + 2), Some(Token::Literal(_))) =>
            {
                index += 3;
            }
            _ => return None,
        }
        first = false;
        match tokens.get(index)? {
            Token::Punct(',') => {
                index += 1;
                if tokens.get(index) == Some(&Token::Punct(')')) {
                    return Some(index + 1);
                }
            }
            Token::Punct(')') => return Some(index + 1),
            _ => return None,
        }
    }
}

/// Return the literal path arguments of a script that passes the check.
pub(crate) fn literal_paths(script: &str) -> Option<Vec<String>> {
    if script.len() > 16 * 1024 {
        return None;
    }
    let tokens = tokenize(script)?;
    let mut paths = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            Token::Ident(name) if name == "import" => index = plain_import(&tokens, index + 1)?,
            Token::Ident(name) if name == "from" => index = from_import(&tokens, index + 1)?,
            Token::Ident(name)
                if name == "as" || name.contains("__") || DENIED.contains(&name.as_str()) =>
            {
                return None;
            }
            Token::Ident(name) if SINKS.contains(&name.as_str()) => {
                index = literal_arguments(&tokens, index + 1, name == "open", &mut paths)?;
            }
            _ => index += 1,
        }
    }
    Some(paths)
}

#[cfg(test)]
mod tests {
    use super::literal_paths;

    #[test]
    fn literal_file_scripts_return_their_paths() {
        assert_eq!(
            literal_paths("open('a.md','w').write('x')"),
            Some(vec!["a.md".into(), "w".into()])
        );
        assert_eq!(
            literal_paths(
                "import pathlib\nfrom pathlib import Path\ntext = Path('plan.md').read_text()\nPath('plan.md').write_text(text.replace('a', 'b'))"
            ),
            Some(vec![
                "plan.md".into(),
                "plan.md".into(),
                "a".into(),
                "b".into()
            ])
        );
        assert_eq!(literal_paths("print(1 + 2)"), Some(vec![]));
        assert_eq!(
            literal_paths("Path('d').unlink()  # remove"),
            Some(vec!["d".into()])
        );
    }

    #[test]
    fn dynamic_or_unlisted_constructs_are_rejected() {
        for script in [
            "import os",
            "import subprocess",
            "import json as j",
            "from os import system",
            "from pathlib import Path as P",
            "import os.path",
            "open(name)",
            "open('a' + b)",
            "open('a' 'b')",
            "open('%s' % x)",
            "f = open",
            "p = Path\np('x')",
            "Path('a') / 'b'",
            "Path('a').joinpath('b')",
            "Path('a').resolve()",
            "Path.cwd()",
            "Path('a').rename(target)",
            "Path('a').glob('*')",
            "Path('a').iterdir()",
            "Path('/ws/a').parent.parent.rmdir()",
            "eval('1')",
            "exec('1')",
            "__import__('os')",
            "x.__class__",
            "f'{x}'",
            "b'x'",
            "'''x'''",
            "'a\\x2e'",
            "'a'.join(x)",
            "'{}'.format(x)",
            "chr(47)",
            "open('a', opener=f)",
            "open('a\nb')",
            "open('unterminated",
            "x = \\\n1",
            "open()",
        ] {
            assert_eq!(literal_paths(script), None, "{script}");
        }
    }
}
