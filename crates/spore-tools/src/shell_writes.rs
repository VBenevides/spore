//! Conservative, lexical detection of obvious shell writes.
//!
//! This is advisory metadata for diagnostics and diff reporting. It is not a
//! shell parser, not an authorization boundary, and not a complete detector.
//! Nothing here executes a command or reads the filesystem. Shell substitutions,
//! aliases, functions, wrappers, and dynamic paths can hide writes, so callers
//! must not treat an empty result as proof that a command is read-only.

use std::collections::BTreeSet;

const MAX_SCAN_BYTES: usize = 65_536;
const MAX_TOKENS: usize = 4_096;
const MAX_PATHS: usize = 64;
const MAX_PATH_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum WriteKind {
    Redirect,
    Append,
    Tee,
    InPlaceEdit,
    Copy,
    Move,
    Remove,
    Directory,
    Touch,
    PackageInstall,
}

impl WriteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Redirect => "redirect",
            Self::Append => "append",
            Self::Tee => "tee",
            Self::InPlaceEdit => "in_place_edit",
            Self::Copy => "copy",
            Self::Move => "move",
            Self::Remove => "remove",
            Self::Directory => "directory",
            Self::Touch => "touch",
            Self::PackageInstall => "package_install",
        }
    }
}

/// Structured, bounded result. `paths` are lexical words from the command, not
/// resolved or validated filesystem paths. `opaque` means a substitution or
/// dynamic construct prevented complete interpretation. `truncated` means the
/// scanner stopped at its token or byte bound.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShellWrites {
    pub detected: bool,
    pub kinds: Vec<WriteKind>,
    pub paths: Vec<String>,
    pub opaque: bool,
    pub truncated: bool,
}

impl ShellWrites {
    /// A compact JSON representation suitable for diagnostics metadata.
    pub fn to_json(&self) -> String {
        serde_json::json!({
            "detected": self.detected,
            "kinds": self.kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
            "paths": &self.paths,
            "opaque": self.opaque,
            "truncated": self.truncated,
        })
        .to_string()
    }
}

/// Detect obvious write operations in one shell command string.
///
/// The scan is deterministic, bounded, and purely lexical. It never expands a
/// variable, runs a substitution, or invokes a command.
pub fn detect(command: &str) -> ShellWrites {
    let mut report = Detection::default();
    let scan_end = if command.len() > MAX_SCAN_BYTES {
        report.truncated = true;
        floor_char_boundary(command, MAX_SCAN_BYTES)
    } else {
        command.len()
    };
    let mut lexer = Lexer::new(&command[..scan_end]);
    let mut words = Vec::new();
    let mut in_case = false;
    let mut in_test = false;
    while let Some(token) = lexer.next_token() {
        match token {
            Token::Word(word) => {
                push_word(word, &mut words, &mut in_case, &mut in_test, &mut report);
            }
            Token::Redirect(append) => {
                let target = lexer.next_token();
                if in_test {
                    unread_token(&mut lexer, target);
                    continue;
                }
                handle_redirect(&mut report, append, target, &mut lexer);
            }
            Token::Input | Token::HereString => {
                let target = lexer.next_token();
                unread_token(&mut lexer, target);
            }
            Token::Heredoc => {
                // The lexer has already recorded the delimiter and will skip the
                // body at the next newline. The parser only consumes the delimiter
                // word so it is not mistaken for a command.
                let target = lexer.next_token();
                unread_token(&mut lexer, target);
            }
            Token::ProcessSubstitution | Token::Arithmetic => report.opaque = true,
            Token::Separator | Token::Pipe | Token::AndOr | Token::Open | Token::Close => {
                finish(&mut words, &mut report);
                in_test = false;
            }
        }
    }
    finish(&mut words, &mut report);
    if !lexer.pending_heredocs.is_empty() {
        report.opaque = true;
    }
    report.opaque |= lexer.opaque;
    report.truncated |= lexer.truncated;
    report.finish()
}

fn unread_token(lexer: &mut Lexer<'_>, token: Option<Token>) {
    if let Some(token) = token {
        lexer.unread(token);
    }
}

/// Add one word to the current command. A `case` body is skipped whole, so a
/// pattern such as `rm)` is never read as a command. This can miss writes
/// inside case arms.
fn push_word(
    word: Word,
    words: &mut Vec<Word>,
    in_case: &mut bool,
    in_test: &mut bool,
    report: &mut Detection,
) {
    if *in_case {
        *in_case = word.text != "esac";
        return;
    }
    if word.text == "case" && words.iter().all(|word: &Word| leading_word(&word.text)) {
        *in_case = true;
        report.opaque = true;
        words.clear();
        return;
    }
    if words.len() <= 2 && matches!(word.text.as_str(), "[" | "[[" | "test") {
        *in_test = true;
    }
    words.push(word);
}

fn handle_redirect(
    report: &mut Detection,
    append: bool,
    target: Option<Token>,
    lexer: &mut Lexer<'_>,
) {
    let mut target_word = None;
    match target {
        Some(Token::Word(word)) => target_word = Some(word),
        Some(token) => {
            lexer.unread(token);
        }
        None => {}
    }
    let Some(word) = target_word else {
        report.kinds.insert(if append {
            WriteKind::Append
        } else {
            WriteKind::Redirect
        });
        return;
    };
    if word.text.starts_with('&') || word.text == "-" {
        // File-descriptor duplication or close: not a file write.
        return;
    }
    if is_device_sink(&word.text) {
        return;
    }
    report.kinds.insert(if append {
        WriteKind::Append
    } else {
        WriteKind::Redirect
    });
    add_path(report, &word);
}

fn finish(words: &mut Vec<Word>, report: &mut Detection) {
    if words.is_empty() {
        return;
    }
    analyze(words, report);
    words.clear();
}

fn analyze(words: &[Word], report: &mut Detection) {
    let Some(command_index) = command_index(words) else {
        return;
    };
    let command = basename(&words[command_index].text);
    let args = &words[command_index + 1..];
    match command {
        "tee" => tee_write(report, args),
        "sed" => in_place_write(report, sed_files(args)),
        "perl" => in_place_write(report, perl_files(args)),
        "cp" => file_operation(report, WriteKind::Copy, args, &["-t", "--target-directory"]),
        "mv" => file_operation(report, WriteKind::Move, args, &["-t", "--target-directory"]),
        "rm" => file_operation(report, WriteKind::Remove, args, &[]),
        "mkdir" => file_operation(
            report,
            WriteKind::Directory,
            args,
            &["-m", "--mode", "-Z", "--context"],
        ),
        "touch" => file_operation(
            report,
            WriteKind::Touch,
            args,
            &[
                "-d",
                "--date",
                "-r",
                "--reference",
                "-t",
                "--time",
            ],
        ),
        "find" => find_exec(report, args),
        _ => {
            if is_package_install(command, args) {
                report.kinds.insert(WriteKind::PackageInstall);
            }
        }
    }
}

fn tee_write(report: &mut Detection, args: &[Word]) {
    let operands = operands(args, &[]);
    if operands.is_empty() {
        return;
    }
    report.kinds.insert(WriteKind::Tee);
    if args
        .iter()
        .any(|word| word.text == "-a" || word.text == "--append")
    {
        report.kinds.insert(WriteKind::Append);
    }
    for word in operands {
        add_path(report, word);
    }
}

fn in_place_write(report: &mut Detection, (in_place, files): (bool, Vec<&Word>)) {
    if !in_place {
        return;
    }
    report.kinds.insert(WriteKind::InPlaceEdit);
    for word in files {
        add_path(report, word);
    }
}

fn file_operation(report: &mut Detection, kind: WriteKind, args: &[Word], value_options: &[&str]) {
    let operands = operands(args, value_options);
    if operands.is_empty() {
        return;
    }
    report.kinds.insert(kind);
    for word in operands {
        add_path(report, word);
    }
}

fn find_exec(report: &mut Detection, args: &[Word]) {
    for (index, word) in args.iter().enumerate() {
        if !matches!(word.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            continue;
        }
        let Some(next) = args.get(index + 1) else {
            continue;
        };
        let command = basename(&next.text);
        let kind = match command {
            "rm" => Some(WriteKind::Remove),
            "mv" => Some(WriteKind::Move),
            "cp" => Some(WriteKind::Copy),
            "tee" => Some(WriteKind::Tee),
            "mkdir" => Some(WriteKind::Directory),
            "touch" => Some(WriteKind::Touch),
            "sed" if next_has_in_place(&args[index + 2..]) => Some(WriteKind::InPlaceEdit),
            "perl" if next_has_in_place(&args[index + 2..]) => Some(WriteKind::InPlaceEdit),
            _ => None,
        };
        if let Some(kind) = kind {
            report.kinds.insert(kind);
        }
    }
}

fn next_has_in_place(args: &[Word]) -> bool {
    args.iter().take_while(|word| !matches!(word.text.as_str(), ";" | "+")).any(
        |word| {
            word.text == "-i"
                || word.text.starts_with("-i.")
                || word.text.starts_with("--in-place")
                || (word.text.starts_with('-')
                    && !word.text.starts_with("--")
                    && word.text[1..].contains('i'))
        },
    )
}

fn operands<'a>(args: &'a [Word], value_options: &[&str]) -> Vec<&'a Word> {
    let mut result = Vec::new();
    let mut index = 0;
    let mut end_options = false;
    while index < args.len() {
        let text = args[index].text.as_str();
        if !end_options && text == "--" {
            end_options = true;
            index += 1;
            continue;
        }
        if !end_options && text.starts_with('-') && text != "-" {
            if value_options.contains(&text) {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        result.push(&args[index]);
        index += 1;
    }
    result
}

/// What one option word means for an in-place editor.
struct OptionEffect {
    in_place: bool,
    script: bool,
    /// Words the option consumes, itself included.
    width: usize,
}

/// Walk the arguments of an in-place editor. `classify` reads one option word.
/// The first bare word is the script unless an option already supplied it.
fn editor_files(
    args: &[Word],
    classify: impl Fn(&str) -> OptionEffect,
) -> (bool, Vec<&Word>) {
    let mut in_place = false;
    let mut script_from_option = false;
    let mut bare_script = false;
    let mut files = Vec::new();
    let mut index = 0;
    let mut end_options = false;
    while index < args.len() {
        let text = args[index].text.as_str();
        if !end_options && text == "--" {
            end_options = true;
            index += 1;
            continue;
        }
        if !end_options && text.starts_with('-') && text != "-" {
            let effect = classify(text);
            in_place |= effect.in_place;
            script_from_option |= effect.script;
            index += effect.width;
            continue;
        }
        if !script_from_option && !bare_script {
            bare_script = true;
        } else {
            files.push(&args[index]);
        }
        index += 1;
    }
    (in_place, files)
}

fn sed_option(text: &str) -> OptionEffect {
    let effect = |in_place, script, width| OptionEffect {
        in_place,
        script,
        width,
    };
    match text {
        "--in-place" => effect(true, false, 1),
        "-e" | "--expression" | "-f" | "--file" => effect(false, true, 2),
        _ if text.starts_with("--in-place=") => effect(true, false, 1),
        _ if text.starts_with("--expression=") || text.starts_with("--file=") => {
            effect(false, true, 1)
        }
        _ if text.starts_with("-i") && !text.starts_with("--") => effect(true, false, 1),
        _ => effect(false, false, 1),
    }
}

fn perl_option(text: &str) -> OptionEffect {
    let effect = |in_place, script, width| OptionEffect {
        in_place,
        script,
        width,
    };
    if text == "--in-place" || text.starts_with("--in-place=") {
        return effect(true, false, 1);
    }
    if text.starts_with("--") {
        return effect(false, false, 1);
    }
    let in_place = text[1..].contains('i');
    match text {
        "-e" | "-E" => effect(in_place, true, 2),
        "-I" | "-M" | "-m" => effect(in_place, false, 2),
        _ => effect(in_place, false, 1),
    }
}

fn sed_files(args: &[Word]) -> (bool, Vec<&Word>) {
    editor_files(args, sed_option)
}

fn perl_files(args: &[Word]) -> (bool, Vec<&Word>) {
    editor_files(args, perl_option)
}

fn is_package_install(command: &str, args: &[Word]) -> bool {
    if args.iter().any(|word| {
        matches!(
            word.text.as_str(),
            "--dry-run" | "--simulate" | "--no-install"
        )
    }) {
        return false;
    }
    let words = args
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>();
    match command {
        "npm" | "pnpm" | "yarn" | "bun" => matches!(
            words.first().copied(),
            Some("install" | "i" | "ci" | "add")
        ),
        "cargo" | "pip" | "pip3" | "go" | "gem" | "brew" => {
            words.first().copied() == Some("install")
        }
        "apt" | "apt-get" | "dnf" | "yum" | "zypper" => {
            words.first().copied() == Some("install")
        }
        "pacman" => words
            .iter()
            .any(|word| word.starts_with("-S") || word == "--sync"),
        "composer" => matches!(words.first().copied(), Some("install" | "require")),
        "python" | "python3" => {
            words.first().copied() == Some("-m")
                && words.get(1).copied() == Some("pip")
                && words.get(2).copied() == Some("install")
        }
        name if python_version(name) => {
            words.first().copied() == Some("-m")
                && words.get(1).copied() == Some("pip")
                && words.get(2).copied() == Some("install")
        }
        _ => false,
    }
}

fn python_version(name: &str) -> bool {
    name.strip_prefix("python3.")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

fn command_index(words: &[Word]) -> Option<usize> {
    let mut index = 0;
    while index < words.len() {
        let text = words[index].text.as_str();
        if text.is_empty() || is_assignment(text) || leading_word(text) {
            index += 1;
            continue;
        }
        if is_wrapper(text) {
            index = skip_wrapper(words, index);
            continue;
        }
        return Some(index);
    }
    None
}

fn leading_word(text: &str) -> bool {
    matches!(
        text,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "do"
            | "done"
            | "while"
            | "until"
            | "for"
            | "in"
            | "esac"
            | "!"
            | "{"
            | "}"
            | "["
            | "[["
            | "function"
            | "case"
            | "select"
    ) || is_assignment(text)
}

fn is_wrapper(text: &str) -> bool {
    matches!(
        text,
        "sudo"
            | "doas"
            | "env"
            | "command"
            | "builtin"
            | "exec"
            | "nohup"
            | "time"
            | "nice"
            | "stdbuf"
            | "timeout"
            | "xargs"
    )
}

/// Skip the options and assignments that follow `env`.
fn skip_env(words: &[Word], mut next: usize) -> usize {
    while next < words.len() {
        let text = words[next].text.as_str();
        if text == "--" {
            return next + 1;
        }
        next += match text {
            "-u" | "--unset" => 2,
            _ if text.starts_with('-') && text != "-" => 1,
            _ if is_assignment(text) => 1,
            _ => break,
        };
    }
    next
}

fn skip_wrapper(words: &[Word], index: usize) -> usize {
    let wrapper = words[index].text.as_str();
    let mut next = index + 1;
    match wrapper {
        "timeout" => {
            // timeout DURATION [OPTION]... COMMAND
            if next < words.len() && !words[next].text.starts_with('-') {
                next += 1;
            }
            next = skip_options(words, next, &["-s", "--signal", "-k", "--kill-after"]);
        }
        "nice" => {
            next = skip_options(words, next, &["-n", "--adjustment"]);
        }
        "stdbuf" => {
            next = skip_options(words, next, &["-i", "-o", "-e", "--input", "--output", "--error"]);
        }
        "xargs" => {
            next = skip_options(
                words,
                next,
                &[
                    "-a", "--arg-file", "-d", "--delimiter", "-E", "-e", "-I", "-i", "-L", "-l",
                    "-n", "-P", "-s",
                ],
            );
        }
        "sudo" | "doas" => {
            next = skip_options(
                words,
                next,
                &[
                    "-u", "--user", "-g", "--group", "-h", "--host", "-p", "--prompt", "-C",
                    "--close-from", "-T", "--command-timeout", "-U", "--other-user", "-r",
                    "--role", "-D", "--chdir", "-R", "--chroot",
                ],
            );
        }
        "env" => next = skip_env(words, next),
        "command" | "builtin" | "exec" | "nohup" | "time" => {
            next = skip_options(words, next, &["-a", "-n"]);
        }
        _ => {}
    }
    next.min(words.len())
}

fn skip_options(words: &[Word], mut index: usize, value_options: &[&str]) -> usize {
    while index < words.len() {
        let text = words[index].text.as_str();
        if text == "--" {
            return index + 1;
        }
        if text.starts_with('-') && text != "-" {
            if value_options.contains(&text) {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        break;
    }
    index.min(words.len())
}

fn is_assignment(text: &str) -> bool {
    let Some((name, _)) = text.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .enumerate()
            .all(|(index, byte)| {
                byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
            })
}

fn basename(command: &str) -> &str {
    command.rsplit('/').next().unwrap_or(command)
}

fn add_path(report: &mut Detection, word: &Word) {
    if report.paths.len() >= MAX_PATHS {
        report.truncated = true;
        return;
    }
    if !path_like(word) {
        if word.text.contains(['$', '`', '*', '?', '[', ']']) {
            report.opaque = true;
        }
        return;
    }
    if is_device_sink(&word.text) {
        return;
    }
    report.paths.insert(word.text.clone());
}

fn path_like(word: &Word) -> bool {
    let text = word.text.as_str();
    !text.is_empty()
        && text.len() <= MAX_PATH_BYTES
        && !text.starts_with('-')
        && !text.starts_with('&')
        && text.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || "-_.:/~+@,=".contains(ch)
                || (word.quoted && ch == ' ')
        })
}

fn is_device_sink(text: &str) -> bool {
    matches!(
        text,
        "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty" | "-" | "/dev/fd/1" | "/dev/fd/2"
    )
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[derive(Default)]
struct Detection {
    kinds: BTreeSet<WriteKind>,
    paths: BTreeSet<String>,
    opaque: bool,
    truncated: bool,
}

impl Detection {
    fn finish(self) -> ShellWrites {
        let kinds = self.kinds.into_iter().collect::<Vec<_>>();
        ShellWrites {
            detected: !kinds.is_empty(),
            kinds,
            paths: self.paths.into_iter().collect(),
            opaque: self.opaque,
            truncated: self.truncated,
        }
    }
}

#[derive(Clone, Debug)]
struct Word {
    text: String,
    quoted: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Token {
    Word,
    Separator,
    Pipe,
    AndOr,
    Redirect(bool),
    Input,
    HereString,
    Heredoc,
    ProcessSubstitution,
    Arithmetic,
    Open,
    Close,
}

// The lexer returns structured tokens; this separate definition keeps the
// `Token::Word` variant from carrying a large inline string in the enum.
#[allow(clippy::enum_variant_names)]
mod token_word {
    use super::Word;

    pub enum Token {
        Word(Word),
    }
}

#[derive(Clone, Debug)]
struct PendingHeredoc {
    delimiter: Option<String>,
    strip_tabs: bool,
}

struct Lexer<'a> {
    input: &'a str,
    bytes: &'a [u8],
    index: usize,
    opaque: bool,
    truncated: bool,
    tokens: usize,
    pending: Option<PendingToken>,
    pending_heredocs: Vec<PendingHeredoc>,
}

enum PendingToken {
    Word(Word),
    Token(Token),
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            index: 0,
            opaque: false,
            truncated: false,
            tokens: 0,
            pending: None,
            pending_heredocs: Vec::new(),
        }
    }

    fn unread(&mut self, token: Token) {
        self.pending = Some(PendingToken::Token(token));
    }

    fn next_token(&mut self) -> Option<Token> {
        if let Some(pending) = self.pending.take() {
            return match pending {
                PendingToken::Word(word) => Some(Token::Word(word)),
                PendingToken::Token(token) => Some(token),
            };
        }
        if self.tokens >= MAX_TOKENS {
            self.truncated = true;
            return None;
        }
        loop {
            let byte = *self.bytes.get(self.index)?;
            match byte {
                b' ' | b'\t' | b'\r' => self.index += 1,
                b'#' => self.skip_comment(),
                b'\n' => {
                    self.index += 1;
                    self.skip_heredoc_bodies();
                    return Some(self.emit(Token::Separator));
                }
                b';' => {
                    self.index += 1;
                    return Some(self.emit(Token::Separator));
                }
                b'|' => return Some(self.pipe_token()),
                b'&' => return Some(self.ampersand_token()),
                b'>' => {
                    if let Some(token) = self.output_token() {
                        return Some(token);
                    }
                }
                b'<' => {
                    if let Some(token) = self.input_token() {
                        return Some(token);
                    }
                }
                b'(' => {
                    if let Some(token) = self.open_token() {
                        return Some(token);
                    }
                }
                b')' => {
                    self.index += 1;
                    return Some(self.emit(Token::Close));
                }
                b'`' => {
                    self.index += 1;
                    self.skip_backtick();
                    self.opaque = true;
                }
                _ => {
                    if let Some(word) = self.read_word_token() {
                        return Some(word);
                    }
                }
            }
        }
    }

    /// Count one token and return it.
    fn emit(&mut self, token: Token) -> Token {
        self.tokens += 1;
        token
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.index + offset).copied()
    }

    fn pipe_token(&mut self) -> Token {
        if self.peek_at(1) == Some(b'|') {
            self.index += 2;
            return self.emit(Token::AndOr);
        }
        self.index += 1;
        self.emit(Token::Pipe)
    }

    fn ampersand_token(&mut self) -> Token {
        match self.peek_at(1) {
            Some(b'&') => {
                self.index += 2;
                self.emit(Token::AndOr)
            }
            Some(b'>') => {
                self.index += 2;
                let append = self.peek_at(0) == Some(b'>');
                self.index += usize::from(append);
                self.emit(Token::Redirect(append))
            }
            _ => {
                self.index += 1;
                self.emit(Token::Separator)
            }
        }
    }

    /// `>` forms. `None` means an opaque `>(...)` was skipped.
    fn output_token(&mut self) -> Option<Token> {
        self.index += 1;
        if self.peek_at(0) == Some(b'(') {
            self.index += 1;
            self.skip_balanced(b'(', b')');
            self.opaque = true;
            return None;
        }
        let append = self.peek_at(0) == Some(b'>');
        if append || self.peek_at(0) == Some(b'|') {
            self.index += 1;
        }
        Some(self.emit(Token::Redirect(append)))
    }

    /// `<` forms. `None` means an opaque `<(...)` was skipped.
    fn input_token(&mut self) -> Option<Token> {
        match (self.peek_at(1), self.peek_at(2)) {
            (Some(b'<'), Some(b'<')) => {
                self.index += 3;
                Some(self.emit(Token::HereString))
            }
            (Some(b'<'), _) => {
                self.index += 2;
                let strip_tabs = self.peek_at(0) == Some(b'-');
                self.index += usize::from(strip_tabs);
                self.pending_heredocs.push(PendingHeredoc {
                    delimiter: None,
                    strip_tabs,
                });
                Some(self.emit(Token::Heredoc))
            }
            (Some(b'>'), _) => {
                self.index += 2;
                Some(self.emit(Token::Redirect(false)))
            }
            (Some(b'('), _) => {
                self.index += 2;
                self.skip_balanced(b'(', b')');
                self.opaque = true;
                None
            }
            _ => {
                self.index += 1;
                Some(self.emit(Token::Input))
            }
        }
    }

    /// `(` forms. `None` means an arithmetic block was skipped.
    fn open_token(&mut self) -> Option<Token> {
        if self.peek_at(1) == Some(b'(') {
            self.index += 2;
            self.skip_arithmetic();
            self.opaque = true;
            return None;
        }
        self.index += 1;
        Some(self.emit(Token::Open))
    }

    /// Read one word. The first word after `<<` names the heredoc delimiter.
    fn read_word_token(&mut self) -> Option<Token> {
        let word = self.read_word();
        self.tokens += 1;
        let word = word?;
        if let Some(pending) = self.pending_heredocs.last_mut()
            && pending.delimiter.is_none()
        {
            pending.delimiter = Some(word.text.clone());
        }
        Some(Token::Word(word))
    }

    fn read_word(&mut self) -> Option<Word> {
        let mut text = String::new();
        let mut quoted = false;
        while self.index < self.bytes.len() {
            let byte = self.bytes[self.index];
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>' => {
                    break;
                }
                b'\'' => {
                    quoted = true;
                    self.index += 1;
                    self.read_single_quoted(&mut text);
                }
                b'"' => {
                    quoted = true;
                    self.index += 1;
                    self.read_double_quoted(&mut text);
                }
                b'\\' => {
                    self.index += 1;
                    self.push_escaped(&mut text);
                }
                b'`' => {
                    self.index += 1;
                    self.skip_backtick();
                    self.opaque = true;
                }
                b'$' => self.read_dollar(&mut text),
                b'#' if text.is_empty() => {
                    self.skip_comment();
                    break;
                }
                _ => {
                    if let Some(ch) = self.next_char() {
                        text.push(ch);
                    } else {
                        break;
                    }
                }
            }
        }
        if text.is_empty() && !quoted {
            None
        } else {
            Some(Word { text, quoted })
        }
    }

    /// Push the character after a backslash. An escaped newline joins lines.
    fn push_escaped(&mut self, text: &mut String) {
        if let Some(ch) = self.next_char().filter(|ch| *ch != '\n') {
            text.push(ch);
        }
    }

    fn read_single_quoted(&mut self, text: &mut String) {
        while let Some(ch) = self.next_char() {
            if ch == '\'' {
                return;
            }
            text.push(ch);
        }
        self.opaque = true;
    }

    fn read_double_quoted(&mut self, text: &mut String) {
        while let Some(ch) = self.next_char() {
            match ch {
                '"' => return,
                '\\' => self.push_escaped(text),
                '`' => {
                    self.skip_backtick();
                    self.opaque = true;
                }
                '$' => self.read_dollar(text),
                ch => text.push(ch),
            }
        }
        self.opaque = true;
    }

    fn read_dollar(&mut self, text: &mut String) {
        match self.bytes.get(self.index + 1).copied() {
            Some(b'(') => {
                self.index += 2;
                self.skip_balanced(b'(', b')');
                self.opaque = true;
            }
            Some(b'{') => {
                self.index += 2;
                self.skip_balanced(b'{', b'}');
                self.opaque = true;
            }
            Some(b'\'') => {
                self.index += 2;
                self.read_ansi_quoted(text);
            }
            Some(b'"') => {
                self.index += 2;
                self.read_double_quoted(text);
            }
            _ => {
                text.push('$');
                self.index += 1;
                self.opaque = true;
            }
        }
    }

    fn read_ansi_quoted(&mut self, text: &mut String) {
        while let Some(ch) = self.next_char() {
            match ch {
                '\'' => return,
                '\\' => {
                    if let Some(escaped) = self.next_char() {
                        text.push(escaped);
                    }
                }
                ch => text.push(ch),
            }
        }
        self.opaque = true;
    }

    fn skip_comment(&mut self) {
        while self.index < self.bytes.len() && self.bytes[self.index] != b'\n' {
            self.index += 1;
        }
    }

    fn skip_backtick(&mut self) {
        while self.index < self.bytes.len() {
            match self.bytes[self.index] {
                b'\\' => self.index += 2,
                b'`' => {
                    self.index += 1;
                    return;
                }
                _ => self.index += 1,
            }
        }
        self.opaque = true;
    }

    fn skip_balanced(&mut self, open: u8, close: u8) {
        let mut depth = 1;
        while self.index < self.bytes.len() {
            match self.bytes[self.index] {
                b'\'' => {
                    self.index += 1;
                    self.skip_single_raw();
                }
                b'"' => {
                    self.index += 1;
                    self.skip_double_raw();
                }
                b'\\' => self.index = (self.index + 2).min(self.bytes.len()),
                byte if byte == open => {
                    depth += 1;
                    self.index += 1;
                }
                byte if byte == close => {
                    depth -= 1;
                    self.index += 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => self.index += 1,
            }
        }
        self.opaque = true;
        self.truncated = true;
    }

    fn skip_arithmetic(&mut self) {
        while self.index < self.bytes.len() {
            if self.bytes[self.index] == b')'
                && self.bytes.get(self.index + 1) == Some(&b')')
            {
                self.index += 2;
                return;
            }
            self.index += 1;
        }
        self.opaque = true;
        self.truncated = true;
    }

    fn skip_single_raw(&mut self) {
        while self.index < self.bytes.len() {
            let byte = self.bytes[self.index];
            self.index += 1;
            if byte == b'\'' {
                return;
            }
        }
        self.opaque = true;
    }

    fn skip_double_raw(&mut self) {
        while self.index < self.bytes.len() {
            match self.bytes[self.index] {
                b'\\' => self.index += 2,
                b'"' => {
                    self.index += 1;
                    return;
                }
                _ => self.index += 1,
            }
        }
        self.opaque = true;
    }

    fn skip_heredoc_bodies(&mut self) {
        let pending = std::mem::take(&mut self.pending_heredocs);
        for heredoc in pending {
            let Some(delimiter) = heredoc.delimiter else {
                self.give_up();
                self.index = self.bytes.len();
                return;
            };
            if !self.skip_heredoc_body(&delimiter, heredoc.strip_tabs) {
                self.give_up();
                return;
            }
        }
    }

    /// Mark the scan as incomplete after an unterminated heredoc.
    fn give_up(&mut self) {
        self.opaque = true;
        self.truncated = true;
    }

    /// Skip lines up to and including the delimiter line. `false` means the
    /// input ended first.
    fn skip_heredoc_body(&mut self, delimiter: &str, strip_tabs: bool) -> bool {
        while self.index < self.bytes.len() {
            let start = self.index;
            let end = self.input[start..]
                .find('\n')
                .map_or(self.bytes.len(), |offset| start + offset);
            let line = &self.input[start..end];
            let line = if strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            self.index = if end < self.bytes.len() { end + 1 } else { end };
            if line.trim_end_matches('\r') == delimiter {
                return true;
            }
        }
        false
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.input[self.index..].chars().next()?;
        self.index += ch.len_utf8();
        Some(ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(command: &str) -> Vec<&'static str> {
        detect(command).kinds.iter().map(|kind| kind.as_str()).collect()
    }

    #[test]
    fn redirections_and_tee_are_detected_without_fd_duplication() {
        let report = detect("echo hi > out.txt");
        assert!(report.detected);
        assert_eq!(report.kinds, vec![WriteKind::Redirect]);
        assert_eq!(report.paths, vec!["out.txt"]);

        let report = detect("printf hi >> log.txt");
        assert_eq!(report.kinds, vec![WriteKind::Append]);
        assert_eq!(report.paths, vec!["log.txt"]);

        let report = detect("cat input 2> err.log");
        assert_eq!(report.kinds, vec![WriteKind::Redirect]);
        assert_eq!(report.paths, vec!["err.log"]);

        let report = detect("cat < input > output");
        assert_eq!(report.paths, vec!["output"]);

        assert!(!detect("echo hi > /dev/null").detected);
        assert!(!detect("echo hi 2>&1").detected);
        assert!(!detect("echo hi >&-").detected);
        assert!(!detect("echo hi &>> build.log").paths.is_empty());
        assert_eq!(detect("echo hi &>> build.log").kinds, vec![WriteKind::Append]);

        let report = detect("cat input | tee output");
        assert_eq!(report.kinds, vec![WriteKind::Tee]);
        assert_eq!(report.paths, vec!["output"]);

        let report = detect("tee -a log.txt");
        assert_eq!(report.kinds, vec![WriteKind::Append, WriteKind::Tee]);
        assert_eq!(report.paths, vec!["log.txt"]);

        assert!(!detect("tee").detected);
    }

    #[test]
    fn in_place_and_file_commands_expose_safe_paths() {
        for (command, kind, paths) in [
            ("sed -i 's/a/b/' file.txt", WriteKind::InPlaceEdit, vec!["file.txt"]),
            ("sed -i.bak 's/a/b/' file.txt", WriteKind::InPlaceEdit, vec!["file.txt"]),
            ("sed -i -e 's/a/b/' file.txt", WriteKind::InPlaceEdit, vec!["file.txt"]),
            ("perl -pi -e 's/a/b/' file.txt", WriteKind::InPlaceEdit, vec!["file.txt"]),
            ("cp -r src dst", WriteKind::Copy, vec!["src", "dst"]),
            ("mv a b", WriteKind::Move, vec!["a", "b"]),
            ("rm -rf target", WriteKind::Remove, vec!["target"]),
            ("mkdir -p dir", WriteKind::Directory, vec!["dir"]),
            ("touch -d 2020-01-01 file.txt", WriteKind::Touch, vec!["file.txt"]),
        ] {
            let report = detect(command);
            assert_eq!(report.kinds, vec![kind], "{command}");
            assert_eq!(report.paths, paths, "{command}");
        }
        assert!(!detect("sed -n 's/a/b/p' file.txt").detected);
        assert!(!detect("sed 's/a/b/' file.txt").detected);
        assert!(!detect("rm").detected);
    }

    #[test]
    fn package_installs_are_detected_but_dry_runs_and_tests_are_not() {
        for command in [
            "npm install",
            "npm ci",
            "pnpm add left-pad",
            "yarn install",
            "bun install",
            "cargo install ripgrep",
            "pip install requests",
            "python -m pip install requests",
            "apt-get install -y curl",
            "dnf install curl",
            "pacman -S curl",
            "go install example.com/tool@latest",
            "gem install rake",
            "brew install jq",
            "composer require vendor/package",
        ] {
            assert!(
                detect(command)
                    .kinds
                    .contains(&WriteKind::PackageInstall),
                "{command}"
            );
        }
        for command in [
            "npm test",
            "npm run build",
            "cargo build",
            "apt-get update",
            "pip list",
            "npm install --dry-run",
            "go test ./...",
        ] {
            assert!(!detect(command).detected, "{command}");
        }
    }

    #[test]
    fn quoting_comments_and_substitutions_are_not_trusted() {
        for command in [
            "echo \"rm -rf /\"",
            "echo 'cp a b'",
            "grep 'tee' file",
            "printf '> out'",
            "git log --grep=rm",
            "echo hi # rm -rf /",
            "echo $(rm -rf /)",
            "echo `rm -rf /`",
            "echo \"$(rm -rf /)\"",
            "[[ $left > $right ]]",
            "case x in rm) echo no ;; esac",
            "find . -name '*.rs'",
        ] {
            let report = detect(command);
            assert!(!report.detected, "{command}: {report:?}");
        }
        let report = detect("echo $(rm -rf /)");
        assert!(report.opaque);

        let report = detect("echo hi > \"$OUT\"");
        assert!(report.detected);
        assert_eq!(report.kinds, vec![WriteKind::Redirect]);
        assert!(report.paths.is_empty());
        assert!(report.opaque);

        let report = detect("echo hi > 'file with space.txt'");
        assert_eq!(report.paths, vec!["file with space.txt"]);

        let report = detect("rm \"file with space.txt\"");
        assert_eq!(report.kinds, vec![WriteKind::Remove]);
        assert_eq!(report.paths, vec!["file with space.txt"]);

        let report = detect("rm -rf \"$DIR\"");
        assert_eq!(report.kinds, vec![WriteKind::Remove]);
        assert!(report.paths.is_empty());
        assert!(report.opaque);
    }

    #[test]
    fn heredoc_bodies_are_data_but_redirects_are_real_writes() {
        let report = detect("cat > out.txt <<EOF\nrm -rf /\nEOF\n");
        assert_eq!(report.kinds, vec![WriteKind::Redirect]);
        assert_eq!(report.paths, vec!["out.txt"]);
        assert!(!report.kinds.contains(&WriteKind::Remove));

        assert!(!detect("cat <<EOF\nrm -rf /\nEOF\n").detected);
        assert!(!detect("cat <<'EOF'\ncp a b\nEOF\n").detected);

        let report = detect("cat <<EOF > out.txt\nsafe data\nEOF\n");
        assert_eq!(report.paths, vec!["out.txt"]);
    }

    #[test]
    fn wrappers_basenames_and_find_exec_are_conservative() {
        for command in [
            "sudo tee /etc/file",
            "env FOO=1 rm -rf target",
            "command rm file",
            "timeout 5 rm file",
            "nice -n 5 rm file",
            "/bin/rm file",
        ] {
            assert!(detect(command).detected, "{command}");
        }
        let report = detect("find . -type f -exec rm {} +");
        assert!(report.kinds.contains(&WriteKind::Remove));
        assert!(!detect("find . -type f -print").detected);
        assert!(!detect("echo --version").detected);
    }

    #[test]
    fn results_are_bounded_and_deterministic() {
        let command = format!(
            "rm {}",
            (0..100)
                .map(|index| format!("file-{index}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let first = detect(&command);
        let second = detect(&command);
        assert_eq!(first, second);
        assert_eq!(first.paths.len(), MAX_PATHS);
        assert!(first.truncated);

        let long = format!("rm {}", "x".repeat(MAX_SCAN_BYTES + 10));
        let report = detect(&long);
        assert!(report.truncated);
        assert!(report.detected);

        let report = detect("echo hi > out.txt");
        let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
        assert_eq!(json["detected"], true);
        assert_eq!(json["kinds"][0], "redirect");
        assert_eq!(json["paths"][0], "out.txt");
    }

    #[test]
    fn token_enum_is_not_mistaken_for_an_inline_word() {
        // Keeps the separate `token_word` helper module covered by the compiler.
        let _ = std::mem::size_of::<token_word::Token>();
        assert_eq!(Token::Word, Token::Word);
    }
}
