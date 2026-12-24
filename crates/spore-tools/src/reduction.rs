use spore_policy::{ExecutionError, ExecutionOutput};
use std::{borrow::Cow, io::Write};

/// Reduction is deliberately bounded. Larger or already truncated results stay
/// byte-for-byte visible because the recovery capture would not cover them.
const MAX_INPUT_BYTES: usize = 1_048_576;
/// Visible stdout after reduction, excluding a short recovery marker.
const MAX_VISIBLE_BYTES: usize = 32 * 1024;
/// Test logs recur in every later request; keep a smaller recoverable preview.
const MAX_TEST_VISIBLE_BYTES: usize = 8 * 1024;
const MAX_TEST_VISIBLE_LINES: usize = 120;
/// Space reserved for the recovery marker so the final stdout stays bounded.
const MARKER_RESERVE: usize = 512;
/// Keep the beginning and end of long non-progress output.
const MAX_VISIBLE_LINES: usize = 400;
const MAX_PROTECTED_LINES: usize = 100;
const MIN_SAVINGS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Family {
    Cargo,
    Npm,
    Pnpm,
    Yarn,
    Bun,
    Mocha,
    Pytest,
    GoTest,
    Make,
    GitStatus,
    GitDiff,
    GitLog,
    Rg,
    Grep,
    Ls,
    Find,
    Docker,
    Podman,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Test,
    Build,
    Install,
    Status,
    Diff,
    Log,
    Search,
    List,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Profile {
    family: Family,
    mode: Mode,
}

impl Profile {
    const fn new(family: Family, mode: Mode) -> Self {
        Self { family, mode }
    }
}

/// Recognize one simple invocation, optionally after `cd PATH && ` with a single
/// safe, non-option path. This is a fixed allowlist, never a shell parser. Other
/// compounds, pipelines, redirections, substitutions, quotes, and comments stay
/// ineligible. Simple Mocha file globs are allowed. No command is rewritten.
pub(crate) fn classify(command: &str) -> Option<Profile> {
    if command.is_empty() || command != command.trim() || command.contains(['\n', '\r', '\t']) {
        return None;
    }
    let command = if let Some((directory, invocation)) = command.split_once(" && ") {
        let directory = directory.strip_prefix("cd ")?;
        if !safe_argument(directory) || directory.starts_with('-') {
            return None;
        }
        invocation
    } else {
        command
    };
    let tokens = command.split(' ').collect::<Vec<_>>();
    let (name, args) = tokens.split_first()?;
    let mocha = matches!(
        *name,
        "mocha" | "./node_modules/.bin/mocha" | "node_modules/.bin/mocha"
    ) || (*name == "npx"
        && matches!(args, ["mocha", ..] | ["--no-install", "mocha", ..]));
    if !safe_argument(name)
        || args.iter().any(|token| {
            !safe_argument(token)
                && !(mocha
                    && !token.is_empty()
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:/=+,@*?[]".contains(&b)))
        })
    {
        return None;
    }
    if mocha {
        return Some(Profile::new(Family::Mocha, Mode::Test));
    }
    match *name {
        "cargo" => cargo(args),
        "npm" => node(Family::Npm, args, false),
        "pnpm" => node(Family::Pnpm, args, false),
        "yarn" => node(Family::Yarn, args, true),
        "bun" => node(Family::Bun, args, false),
        "pytest" => Some(Profile::new(Family::Pytest, Mode::Test)),
        "python" | "python3" => python_pytest(args),
        name if python_version(name) => python_pytest(args),
        "go" => (args.first() == Some(&"test")).then(|| Profile::new(Family::GoTest, Mode::Test)),
        "make" | "gmake" => Some(Profile::new(Family::Make, Mode::Build)),
        "git" => match *args.first()? {
            "status" => Some(Profile::new(Family::GitStatus, Mode::Status)),
            "diff" => Some(Profile::new(Family::GitDiff, Mode::Diff)),
            "log" => Some(Profile::new(Family::GitLog, Mode::Log)),
            _ => None,
        },
        "rg" => Some(Profile::new(Family::Rg, Mode::Search)),
        "grep" => Some(Profile::new(Family::Grep, Mode::Search)),
        "ls" => Some(Profile::new(Family::Ls, Mode::List)),
        "find" => Some(Profile::new(Family::Find, Mode::List)),
        "docker" => container(Family::Docker, args),
        "podman" => container(Family::Podman, args),
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
enum SearchToken {
    Word(String),
    And,
    Pipe,
}

/// Quote-aware tokenizer for search status classification only. It rejects
/// expansions, control characters, redirections, lists, and other operators.
fn search_tokens(command: &str) -> Option<Vec<SearchToken>> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote = None;
    let mut chars = command.chars().peekable();
    while let Some(character) = chars.next() {
        if let Some(delimiter) = quote {
            match character {
                '\n' | '\r' | '\0' => return None,
                '`' | '$' => return None,
                '\\' => {
                    let next = chars.next()?;
                    if matches!(next, '\n' | '\r' | '\0') {
                        return None;
                    }
                    word.push(next);
                    in_word = true;
                }
                c if c == delimiter => quote = None,
                c => {
                    word.push(c);
                    in_word = true;
                }
            }
            continue;
        }
        match character {
            '\'' | '"' => {
                quote = Some(character);
                in_word = true;
            }
            '\\' => {
                let next = chars.next()?;
                if matches!(next, '\n' | '\r' | '\0') {
                    return None;
                }
                word.push(next);
                in_word = true;
            }
            ' ' => {
                if in_word {
                    tokens.push(SearchToken::Word(std::mem::take(&mut word)));
                    in_word = false;
                }
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                if in_word {
                    tokens.push(SearchToken::Word(std::mem::take(&mut word)));
                    in_word = false;
                }
                tokens.push(SearchToken::And);
            }
            '|' if chars.peek() != Some(&'|') => {
                if in_word {
                    tokens.push(SearchToken::Word(std::mem::take(&mut word)));
                    in_word = false;
                }
                tokens.push(SearchToken::Pipe);
            }
            '\n' | '\r' | '\t' | '\0' | ';' | '&' | '|' | '`' | '$' | '>' | '<' | '(' | ')'
            | '{' | '}' | '#' => return None,
            c if c.is_control() => return None,
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_word {
        tokens.push(SearchToken::Word(word));
    }
    (!tokens.is_empty()).then_some(tokens)
}

fn strip_leading_cd(tokens: &[SearchToken]) -> Option<&[SearchToken]> {
    let Some(SearchToken::Word(program)) = tokens.first() else {
        return Some(tokens);
    };
    if program != "cd" {
        return Some(tokens);
    }
    let Some(SearchToken::Word(directory)) = tokens.get(1) else {
        return None;
    };
    if tokens.get(2) != Some(&SearchToken::And)
        || directory.is_empty()
        || directory.starts_with('-')
    {
        return None;
    }
    Some(&tokens[3..])
}

/// One search command occupies one stage. Each argument is already tokenized,
/// so quoted patterns and include globs stay visible without shell expansion.
fn search_words(words: &[String]) -> bool {
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    matches!(program.as_str(), "grep" | "rg") && !args.is_empty()
}

fn limiter_words(words: &[String]) -> bool {
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    if !matches!(program.as_str(), "head" | "tail") {
        return false;
    }
    let mut index = 0;
    while index < args.len() {
        let word = &args[index];
        if word == "-n" {
            index += 1;
            let Some(count) = args.get(index) else {
                return false;
            };
            if count.is_empty() || !count.bytes().all(|byte| byte.is_ascii_digit()) {
                return false;
            }
        } else {
            let digits = word.strip_prefix('-').unwrap_or(word);
            let digits = digits.strip_prefix('n').unwrap_or(digits);
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return false;
            }
        }
        index += 1;
    }
    true
}

/// Only an unambiguous search invocation can turn exit 1 into a normal no-match.
pub(crate) fn search_only(command: &str) -> bool {
    let Some(tokens) = search_tokens(command) else {
        return false;
    };
    let Some(rest) = strip_leading_cd(&tokens) else {
        return false;
    };
    if rest
        .iter()
        .any(|token| !matches!(token, SearchToken::Word(_)))
    {
        return false;
    }
    let words: Vec<String> = rest
        .iter()
        .filter_map(|token| match token {
            SearchToken::Word(word) => Some(word.clone()),
            _ => None,
        })
        .collect();
    search_words(&words)
}

/// True for `grep`/`rg` commands, optionally piped through `head`/`tail` and
/// chained with `&&`, so exit 1 can only mean that a search found nothing.
/// Redirections, substitutions, `;`, `||`, and every other program stay
/// ineligible.
pub(crate) fn search_pipeline_only(command: &str) -> bool {
    let Some(tokens) = search_tokens(command) else {
        return false;
    };
    let Some(rest) = strip_leading_cd(&tokens) else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let mut seen = false;
    let mut index = 0;
    while index < rest.len() {
        let mut stages: Vec<Vec<String>> = vec![Vec::new()];
        while index < rest.len() {
            match &rest[index] {
                SearchToken::Word(word) => {
                    stages.last_mut().expect("stage exists").push(word.clone());
                    index += 1;
                }
                SearchToken::Pipe => {
                    if stages.last().is_none_or(Vec::is_empty) {
                        return false;
                    }
                    stages.push(Vec::new());
                    index += 1;
                }
                SearchToken::And => {
                    if stages.last().is_none_or(Vec::is_empty) {
                        return false;
                    }
                    index += 1;
                    break;
                }
            }
        }
        if stages.last().is_none_or(Vec::is_empty) {
            return false;
        }
        if !search_words(&stages[0]) {
            return false;
        }
        if !stages[1..].iter().all(|stage| limiter_words(stage)) {
            return false;
        }
        seen = true;
    }
    seen
}

fn cargo(args: &[&str]) -> Option<Profile> {
    let mut index = 0;
    if args.first()?.starts_with('+') {
        index = 1;
    }
    match args.get(index)? {
        &"test" => Some(Profile::new(Family::Cargo, Mode::Test)),
        &"build" | &"check" | &"clippy" => Some(Profile::new(Family::Cargo, Mode::Build)),
        _ => None,
    }
}

fn node(family: Family, args: &[&str], bare_install: bool) -> Option<Profile> {
    let Some(&first) = args.first() else {
        return bare_install.then(|| Profile::new(family, Mode::Install));
    };
    match first {
        "test" => Some(Profile::new(family, Mode::Test)),
        "run" | "run-script" => match *args.get(1)? {
            "test" => Some(Profile::new(family, Mode::Test)),
            "build" => Some(Profile::new(family, Mode::Build)),
            _ => None,
        },
        "build" if family != Family::Npm => Some(Profile::new(family, Mode::Build)),
        "install" | "i" | "ci" | "add" => Some(Profile::new(family, Mode::Install)),
        _ => None,
    }
}

fn python_pytest(args: &[&str]) -> Option<Profile> {
    (args.first() == Some(&"-m") && args.get(1) == Some(&"pytest"))
        .then(|| Profile::new(Family::Pytest, Mode::Test))
}

fn python_version(name: &str) -> bool {
    name.strip_prefix("python3.").is_some_and(|rest| {
        !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
    })
}

fn container(family: Family, args: &[&str]) -> Option<Profile> {
    match args.first()? {
        &"ps" | &"images" => Some(Profile::new(family, Mode::List)),
        &"logs" => Some(Profile::new(family, Mode::Log)),
        _ => None,
    }
}

/// Argument tokens cannot introduce another shell word, expansion, redirection,
/// comment, glob, quote, or control character.
fn safe_argument(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/=+,@".contains(&byte))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Noise {
    TestPass,
    Progress,
    Banner,
    Install,
    Hint,
}

#[derive(Default)]
struct Stats {
    test_passes: usize,
    progress: usize,
    banners: usize,
    installs: usize,
    hints: usize,
    controls: bool,
    removed: usize,
}

impl Stats {
    fn record(&mut self, noise: Noise) {
        self.removed += 1;
        match noise {
            Noise::TestPass => self.test_passes += 1,
            Noise::Progress => self.progress += 1,
            Noise::Banner => self.banners += 1,
            Noise::Install => self.installs += 1,
            Noise::Hint => self.hints += 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LineBound {
    total: usize,
    head: usize,
    tail: usize,
    omitted: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ByteBound {
    total: usize,
    omitted: usize,
}

/// A private recovery capture and whether reduction also changed the display.
pub(crate) struct Capture {
    pub(crate) reference: std::path::PathBuf,
    pub(crate) reduced: bool,
}

/// Always retain the original foreground output in private storage. Reduce the
/// visible result only for a recognized command whose caller opted in. A
/// capture failure leaves the output untouched so the caller can report the
/// limitation without losing status or content.
pub(crate) fn capture_and_reduce(
    profile: Option<Profile>,
    output: &mut ExecutionOutput,
    capture_directory: Option<(&std::path::Path, &std::path::Path)>,
) -> Result<Capture, ExecutionError> {
    let reference = capture(output, capture_directory)?;
    let Some(profile) = profile else {
        return Ok(Capture {
            reference,
            reduced: false,
        });
    };
    if output.truncated || output.stdout.len() + output.stderr.len() > MAX_INPUT_BYTES {
        return Ok(Capture {
            reference,
            reduced: false,
        });
    }
    let sanitized = sanitize(&output.stdout);
    let controls = matches!(sanitized, Cow::Owned(_));
    let mut stats = Stats {
        controls,
        ..Stats::default()
    };
    let mut reduced = String::with_capacity(sanitized.len());
    for line in sanitized.split_inclusive('\n') {
        // Errors, warnings, failures, and panics are never treated as noise even
        // when a command exits successfully.
        if output.exit_code == 0
            && !protected(line)
            && let Some(noise) = noise(profile, line)
        {
            stats.record(noise);
        } else {
            reduced.push_str(line);
        }
    }
    let (line_limit, byte_limit) = if profile.mode == Mode::Test {
        (MAX_TEST_VISIBLE_LINES, MAX_TEST_VISIBLE_BYTES)
    } else {
        (MAX_VISIBLE_LINES, MAX_VISIBLE_BYTES)
    };
    let (reduced, line_bound) = limit_lines(reduced, line_limit);
    let (reduced, byte_bound) = limit_bytes_to(reduced, byte_limit - MARKER_RESERVE);
    let (stderr, stderr_bound) = limit_bytes_to(output.stderr.clone(), 8 * 1024);
    if stats.removed == 0
        && !controls
        && line_bound.is_none()
        && byte_bound.is_none()
        && stderr_bound.is_none()
    {
        return Ok(Capture {
            reference,
            reduced: false,
        });
    }
    let saved = output.stdout.len().saturating_sub(reduced.len());
    if stats.removed > 0
        && !controls
        && line_bound.is_none()
        && byte_bound.is_none()
        && stderr_bound.is_none()
        && saved < MIN_SAVINGS
    {
        // Do not discard a small amount of useful context for no benefit.
        return Ok(Capture {
            reference,
            reduced: false,
        });
    }
    let mut description = describe(profile, &stats, line_bound, byte_bound);
    if let Some(bound) = stderr_bound {
        description.push_str(&format!(
            "; stderr kept first and last bytes of {} bytes ({} omitted)",
            bound.total, bound.omitted
        ));
    }
    let mut stdout = reduced;
    stdout.push_str(&format!(
        "\n[Reduced {description}. Private raw capture: {}. Retained until host removal.]\n",
        reference.display()
    ));
    output.stdout = stdout;
    output.stderr = stderr;
    Ok(Capture {
        reference,
        reduced: true,
    })
}

#[cfg(test)]
fn reduce(
    profile: Profile,
    output: &mut ExecutionOutput,
    capture_directory: Option<(&std::path::Path, &std::path::Path)>,
) -> Result<(), ExecutionError> {
    let capture = capture_and_reduce(Some(profile), output, capture_directory)?;
    if !capture.reduced
        && let Some(parent) = capture.reference.parent()
    {
        let _ = std::fs::remove_dir_all(parent);
    }
    Ok(())
}

fn describe(
    profile: Profile,
    stats: &Stats,
    line_bound: Option<LineBound>,
    byte_bound: Option<ByteBound>,
) -> String {
    let mut removed = Vec::new();
    if stats.test_passes > 0 {
        removed.push(format!("{} successful test lines", stats.test_passes));
    }
    if stats.progress > 0 {
        removed.push(format!(
            "{} {} progress lines",
            stats.progress,
            family_label(profile.family)
        ));
    }
    if stats.banners > 0 {
        removed.push(format!("{} package script banner lines", stats.banners));
    }
    if stats.installs > 0 {
        removed.push(format!("{} package install notice lines", stats.installs));
    }
    if stats.hints > 0 {
        removed.push(format!("{} git status hint lines", stats.hints));
    }
    if stats.controls {
        removed.push("terminal control sequences".into());
    }
    let mut bounded = Vec::new();
    if let Some(bound) = line_bound {
        bounded.push(format!(
            "kept first {} and last {} of {} lines",
            bound.head, bound.tail, bound.total
        ));
        if bound.omitted > 0 {
            bounded.push(format!("{} middle lines omitted", bound.omitted));
        }
    }
    if let Some(bound) = byte_bound {
        bounded.push(format!(
            "kept first and last bytes of {} bytes",
            bound.total
        ));
        if bound.omitted > 0 {
            bounded.push(format!("{} middle bytes omitted", bound.omitted));
        }
    }
    match (removed.is_empty(), bounded.is_empty()) {
        (true, true) => "output bounds".into(),
        (true, false) => bounded.join("; "),
        (false, true) => join_and(removed),
        (false, false) => format!("{}; {}", join_and(removed), bounded.join("; ")),
    }
}

fn join_and(mut parts: Vec<String>) -> String {
    match parts.len() {
        0 => String::new(),
        1 => parts.pop().unwrap_or_default(),
        _ => {
            let last = parts.pop().unwrap_or_default();
            format!("{} and {last}", parts.join(", "))
        }
    }
}

fn family_label(family: Family) -> &'static str {
    match family {
        Family::Cargo => "cargo",
        Family::Npm => "npm",
        Family::Pnpm => "pnpm",
        Family::Yarn => "yarn",
        Family::Bun => "bun",
        Family::Mocha => "mocha",
        Family::Pytest => "pytest",
        Family::GoTest => "go test",
        Family::Make => "make",
        Family::GitStatus => "git status",
        Family::GitDiff => "git diff",
        Family::GitLog => "git log",
        Family::Rg => "rg",
        Family::Grep => "grep",
        Family::Ls => "ls",
        Family::Find => "find",
        Family::Docker => "docker",
        Family::Podman => "podman",
    }
}

fn noise(profile: Profile, line: &str) -> Option<Noise> {
    match profile.family {
        Family::Cargo => {
            if profile.mode == Mode::Test && test_pass(line) {
                Some(Noise::TestPass)
            } else {
                cargo_progress(line).then_some(Noise::Progress)
            }
        }
        Family::Npm | Family::Pnpm | Family::Yarn | Family::Bun => node_noise(profile.mode, line),
        Family::Mocha => {
            if node_test_pass(line) {
                Some(Noise::TestPass)
            } else {
                mocha_dots(line).then_some(Noise::Progress)
            }
        }
        Family::Pytest => {
            if pytest_pass(line) {
                Some(Noise::TestPass)
            } else {
                pytest_progress(line).then_some(Noise::Progress)
            }
        }
        Family::GoTest => {
            if go_pass(line) {
                Some(Noise::TestPass)
            } else {
                go_run(line).then_some(Noise::Progress)
            }
        }
        Family::Make => (make_directory(line) || cmake_progress(line)).then_some(Noise::Progress),
        Family::GitStatus => git_status_hint(line).then_some(Noise::Hint),
        Family::GitDiff
        | Family::GitLog
        | Family::Rg
        | Family::Grep
        | Family::Ls
        | Family::Find
        | Family::Docker
        | Family::Podman => None,
    }
}

/// Cargo's status lines are indented and begin with one exact status word. Keep
/// `Finished` so the successful profile and duration remain visible.
fn cargo_progress(line: &str) -> bool {
    let text = line.trim_end_matches(['\r', '\n']);
    let indent = text.len() - text.trim_start_matches(' ').len();
    if !(2..=4).contains(&indent) {
        return false;
    }
    matches!(
        text[indent..].split_ascii_whitespace().next(),
        Some(
            "Adding"
                | "Blocking"
                | "Checking"
                | "Compiling"
                | "Documenting"
                | "Downloaded"
                | "Downloading"
                | "Fresh"
                | "Locking"
                | "Removing"
                | "Updating"
                | "Waiting"
        )
    )
}

/// Keep the conservative test-name grammar used by the original cargo-test
/// reducer, plus the rustdoc form `src/lib.rs - name (line N)`. A line that
/// merely resembles a pass is retained unless every byte is recognized.
fn test_pass(line: &str) -> bool {
    let text = line.trim_end_matches(['\r', '\n']);
    let Some(name) = text
        .strip_prefix("test ")
        .and_then(|text| text.strip_suffix(" ... ok"))
    else {
        return false;
    };
    !name.is_empty()
        && (name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_:".contains(&byte))
            || doc_test_name(name))
}

fn doc_test_name(name: &str) -> bool {
    let Some((source, test)) = name.split_once(" - ") else {
        return false;
    };
    !source.is_empty()
        && source
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./-".contains(&byte))
        && test
            .strip_suffix(')')
            .and_then(|test| test.rsplit_once(" (line "))
            .is_some_and(|(test, line)| {
                !test.is_empty()
                    && line.bytes().all(|byte| byte.is_ascii_digit())
                    && test
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_:. ".contains(&byte))
            })
}

fn node_noise(mode: Mode, line: &str) -> Option<Noise> {
    if node_script_banner(line) {
        return Some(Noise::Banner);
    }
    match mode {
        Mode::Test if node_test_pass(line) => Some(Noise::TestPass),
        Mode::Test if mocha_dots(line) => Some(Noise::Progress),
        Mode::Install if node_install_notice(line) => Some(Noise::Install),
        _ => None,
    }
}

/// npm and friends print a two-line script banner before running a script:
/// `> package@1.0.0 test` and `> jest`. Only a package spec with a version or a
/// single script word is removed; arbitrary lines that merely begin with `>`,
/// including prose such as `> two words`, stay visible.
fn node_script_banner(line: &str) -> bool {
    let text = line.trim_end_matches(['\r', '\n']);
    let Some(rest) = text.strip_prefix("> ") else {
        return false;
    };
    if rest.is_empty()
        || rest != rest.trim_end()
        || !rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/=+,@ ".contains(&byte))
    {
        return false;
    }
    let mut words = rest.split(' ');
    let Some(first) = words.next() else {
        return false;
    };
    let package_spec = first.rsplit_once('@').is_some_and(|(name, version)| {
        !name.is_empty()
            && version
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_digit())
    });
    package_spec || (words.next().is_none() && !first.is_empty())
}

fn mocha_dots(line: &str) -> bool {
    let text = line.trim();
    !text.is_empty()
        && text
            .chars()
            .all(|c| matches!(c, '.' | '․' | '·' | ',' | ' '))
}

fn node_test_pass(line: &str) -> bool {
    let text = line.trim_end_matches(['\r', '\n']).trim_start();
    if let Some(rest) = text.strip_prefix('✓').or_else(|| text.strip_prefix('✔')) {
        // Preserve per-file runner summaries such as
        // `✓ src/example.test.ts (12 tests) 4ms`; only remove individual tests.
        return !rest.is_empty()
            && !rest.contains(" tests)")
            && !rest.contains(" test)")
            && !rest.contains(" files)");
    }
    let Some(rest) = text.strip_prefix("ok ") else {
        return false;
    };
    let Some((number, description)) = rest.split_once(' ') else {
        return rest.bytes().all(|byte| byte.is_ascii_digit());
    };
    number.bytes().all(|byte| byte.is_ascii_digit())
        && description.starts_with("- ")
        && description
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" -_.:/()".contains(&byte))
}

fn node_install_notice(line: &str) -> bool {
    let text = line.trim();
    if text.is_empty() {
        return false;
    }
    (text.starts_with("added ") && text.contains(" package") && text.contains(" in "))
        || (text.starts_with("removed ") && text.contains(" package"))
        || (text.starts_with("changed ") && text.contains(" package"))
        || (text.starts_with("up to date") && text.contains("audited"))
        || (text.starts_with("found ") && text.contains(" vulnerabilities"))
        || (text.starts_with("audited ") && text.contains(" package"))
        || text.starts_with("Packages: +")
        || text.starts_with("Progress: resolved ")
        || text == "Already up to date"
        || text.starts_with("[1/4] Resolving packages")
        || text.starts_with("[2/4] Fetching packages")
        || text.starts_with("[3/4] Linking dependencies")
        || text.starts_with("[4/4] Building fresh packages")
        || text.starts_with("success Saved lockfile")
        || text.starts_with("success Already up-to-date")
        || (text.starts_with("Resolved ") && text.contains(" packages"))
        || text.starts_with("Saved lockfile")
        || (text.starts_with("installed ") && text.contains(" packages"))
}

fn pytest_progress(line: &str) -> bool {
    let text = line.trim();
    let (body, suffix) = match text.rfind('[') {
        Some(index) => (&text[..index], &text[index..]),
        None => (text, ""),
    };
    let body = body.trim_end();
    if body.is_empty() || !body.bytes().all(|byte| b".sxX".contains(&byte)) {
        return false;
    }
    suffix.is_empty()
        || (suffix.starts_with('[')
            && suffix.ends_with(']')
            && suffix[1..suffix.len() - 1]
                .trim()
                .trim_end_matches('%')
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b' '))
}

fn pytest_pass(line: &str) -> bool {
    let text = line.trim_end_matches(['\r', '\n']).trim_end();
    let text = match text.rfind('[') {
        Some(index) if text.ends_with(']') => text[..index].trim_end(),
        _ => text,
    };
    let Some((path, result)) = text.rsplit_once(' ') else {
        return false;
    };
    result == "PASSED"
        && !path.is_empty()
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_:/.-[]".contains(&byte))
}

fn go_run(line: &str) -> bool {
    let text = line.trim_start();
    ["=== RUN", "=== PAUSE", "=== CONT", "=== NAME"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

fn go_pass(line: &str) -> bool {
    line.trim_start().starts_with("--- PASS: ")
}

fn make_directory(line: &str) -> bool {
    let text = line.trim_start();
    (text.starts_with("make") || text.starts_with("gmake"))
        && (text.contains(": Entering directory ") || text.contains(": Leaving directory "))
}

fn cmake_progress(line: &str) -> bool {
    let text = line.trim_start();
    let Some(rest) = text.strip_prefix('[') else {
        return false;
    };
    let Some((percent, rest)) = rest.split_once("%] ") else {
        return false;
    };
    let percent = percent.trim();
    !percent.is_empty()
        && percent.bytes().all(|byte| byte.is_ascii_digit())
        && (rest.starts_with("Building ") || rest.starts_with("Linking "))
}

fn git_status_hint(line: &str) -> bool {
    let text = line.trim();
    text.starts_with("(use \"git ") && text.ends_with(')')
}

/// Assert, build, and test output can contain warnings or failures even with a
/// zero exit status. Never remove a line that carries one of these markers.
fn protected(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "error",
        "warning",
        "fail",
        "panic",
        "fatal",
        "denied",
        "traceback",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn limit_lines(text: String, limit: usize) -> (String, Option<LineBound>) {
    let lines = text.split_inclusive('\n').collect::<Vec<_>>();
    if lines.len() <= limit {
        return (text, None);
    }
    let head = limit / 2;
    let tail = limit - head;
    let middle_end = lines.len() - tail;
    let mut out = String::with_capacity(text.len().min(MAX_VISIBLE_BYTES));
    for line in &lines[..head] {
        out.push_str(line);
    }
    let mut protected_kept = 0;
    let mut omitted = 0;
    for line in &lines[head..middle_end] {
        if protected(line) && protected_kept < MAX_PROTECTED_LINES {
            out.push_str(line);
            protected_kept += 1;
        } else {
            omitted += 1;
        }
    }
    out.push_str(&format!(
        "\n[... {omitted} lines omitted; errors and warnings kept where possible ...]\n"
    ));
    for line in &lines[middle_end..] {
        out.push_str(line);
    }
    (
        out,
        Some(LineBound {
            total: lines.len(),
            head,
            tail,
            omitted,
        }),
    )
}

fn limit_bytes_to(text: String, limit: usize) -> (String, Option<ByteBound>) {
    if text.len() <= limit {
        return (text, None);
    }
    let mut head = limit / 2 - 64;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    if let Some(index) = text[..head].rfind('\n') {
        head = index + 1;
    }
    let mut tail = text.len() - (limit / 2 - 64);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    if let Some(index) = text[tail..].find('\n') {
        tail += index + 1;
    }
    let omitted = text.len().saturating_sub(head + text.len() - tail);
    let mut out = String::with_capacity(limit);
    out.push_str(&text[..head]);
    out.push_str(&format!("\n[... {omitted} bytes omitted ...]\n"));
    out.push_str(&text[tail..]);
    (
        out,
        Some(ByteBound {
            total: text.len(),
            omitted,
        }),
    )
}

/// Remove terminal control sequences, carriage-return redraws, and other
/// control characters from visible stdout. Tabs become one space. Newlines are
/// the only control character retained. The raw capture still holds the original
/// bytes for recovery.
fn sanitize(input: &str) -> Cow<'_, str> {
    let needs_work = input.chars().any(|ch| {
        ch != '\n'
            && (ch == '\x1b'
                || ch.is_control()
                || matches!(
                    ch,
                    '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                ))
    });
    if !needs_work {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => skip_escape(&mut chars),
            '\u{9b}' => skip_csi(&mut chars),
            '\u{9d}' => skip_string(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
            '\r' => {
                // A carriage return redraws the current line. Keep only the final
                // rendering; CRLF still produces the following newline normally.
                match out.rfind('\n') {
                    Some(index) => out.truncate(index + 1),
                    None => out.clear(),
                }
            }
            '\t' => out.push(' '),
            '\n' => out.push('\n'),
            ch if ch.is_control() => {}
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            ch => out.push(ch),
        }
    }
    Cow::Owned(out)
}

fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => skip_csi(chars),
        Some(']') | Some('P') | Some('X') | Some('^') | Some('_') => skip_string(chars),
        Some('(') | Some(')') | Some('*') | Some('+') | Some('-') | Some('.') | Some('/') => {
            chars.next();
        }
        _ => {}
    }
}

fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for ch in chars.by_ref() {
        if ('\x40'..='\x7e').contains(&ch) {
            return;
        }
    }
}

fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(ch) = chars.next() {
        if ch == '\u{7}' {
            return;
        }
        if ch == '\x1b' && chars.peek() == Some(&'\\') {
            chars.next();
            return;
        }
    }
}

fn capture(
    output: &ExecutionOutput,
    capture_directory: Option<(&std::path::Path, &std::path::Path)>,
) -> Result<std::path::PathBuf, ExecutionError> {
    #[cfg(not(unix))]
    return Err(ExecutionError::Denied(
        "output reduction requires verified private capture permissions".into(),
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut builder = tempfile::Builder::new();
        builder
            .prefix("spore-reduced-")
            .permissions(std::fs::Permissions::from_mode(0o700));
        let directory = match capture_directory {
            Some((host, _)) => builder.tempdir_in(host)?,
            None => builder.tempdir()?,
        };
        let path = directory.path().join("raw.json");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        serde_json::to_writer(&mut file, output).map_err(std::io::Error::other)?;
        file.flush()?;
        file.sync_all()?;
        std::fs::File::open(directory.path())?.sync_all()?;
        let reference = match capture_directory {
            Some((_, visible)) => visible
                .join(
                    directory
                        .path()
                        .file_name()
                        .expect("temporary directory name"),
                )
                .join("raw.json"),
            None => path,
        };
        let _retained = directory.keep();
        Ok(reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(stdout: impl Into<String>) -> ExecutionOutput {
        ExecutionOutput {
            stdout: stdout.into(),
            stderr: "warning: keep stderr".into(),
            exit_code: 0,
            truncated: false,
        }
    }

    fn capture_path(stdout: &str) -> std::path::PathBuf {
        let reference = stdout
            .split("Private raw capture: ")
            .nth(1)
            .expect("recovery reference")
            .split(". Retained")
            .next()
            .expect("recovery reference end");
        reference.into()
    }

    fn raw(path: &std::path::Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).expect("raw capture"))
            .expect("raw capture json")
    }

    fn cleanup(path: &std::path::Path) {
        std::fs::remove_dir_all(path.parent().expect("capture parent")).expect("remove capture");
    }

    #[test]
    fn safe_single_family_commands_only() {
        for (command, profile) in [
            ("cargo test", Profile::new(Family::Cargo, Mode::Test)),
            (
                "cd /app && cargo test",
                Profile::new(Family::Cargo, Mode::Test),
            ),
            (
                "cd ../repo && npm test",
                Profile::new(Family::Npm, Mode::Test),
            ),
            (
                "cd /app && npx mocha test/*.js --reporter dot",
                Profile::new(Family::Mocha, Mode::Test),
            ),
            (
                "./node_modules/.bin/mocha",
                Profile::new(Family::Mocha, Mode::Test),
            ),
            (
                "npx mocha test/hash.js --timeout 60000",
                Profile::new(Family::Mocha, Mode::Test),
            ),
            (
                "cd /app && npx --no-install mocha test/hash.js --timeout 60000",
                Profile::new(Family::Mocha, Mode::Test),
            ),
            (
                "cargo test --workspace --all-features --locked --offline",
                Profile::new(Family::Cargo, Mode::Test),
            ),
            (
                "cargo test -p spore-tools --test output filter --locked",
                Profile::new(Family::Cargo, Mode::Test),
            ),
            (
                "cargo +nightly test --workspace",
                Profile::new(Family::Cargo, Mode::Test),
            ),
            ("cargo build", Profile::new(Family::Cargo, Mode::Build)),
            (
                "cargo check -p spore-tools",
                Profile::new(Family::Cargo, Mode::Build),
            ),
            (
                "cargo clippy --workspace --all-targets -- -D warnings",
                Profile::new(Family::Cargo, Mode::Build),
            ),
            ("npm test", Profile::new(Family::Npm, Mode::Test)),
            ("npm run build", Profile::new(Family::Npm, Mode::Build)),
            ("npm ci", Profile::new(Family::Npm, Mode::Install)),
            ("pnpm test", Profile::new(Family::Pnpm, Mode::Test)),
            ("pnpm run build", Profile::new(Family::Pnpm, Mode::Build)),
            ("pnpm install", Profile::new(Family::Pnpm, Mode::Install)),
            ("yarn test", Profile::new(Family::Yarn, Mode::Test)),
            ("yarn build", Profile::new(Family::Yarn, Mode::Build)),
            ("yarn", Profile::new(Family::Yarn, Mode::Install)),
            ("bun test", Profile::new(Family::Bun, Mode::Test)),
            ("bun run build", Profile::new(Family::Bun, Mode::Build)),
            ("bun install", Profile::new(Family::Bun, Mode::Install)),
            ("pytest -q", Profile::new(Family::Pytest, Mode::Test)),
            ("python -m pytest", Profile::new(Family::Pytest, Mode::Test)),
            (
                "python3.12 -m pytest tests/",
                Profile::new(Family::Pytest, Mode::Test),
            ),
            ("go test ./...", Profile::new(Family::GoTest, Mode::Test)),
            ("make -j4", Profile::new(Family::Make, Mode::Build)),
            (
                "git status --short",
                Profile::new(Family::GitStatus, Mode::Status),
            ),
            ("git diff --stat", Profile::new(Family::GitDiff, Mode::Diff)),
            (
                "git log --oneline -5",
                Profile::new(Family::GitLog, Mode::Log),
            ),
            ("rg -n needle src/", Profile::new(Family::Rg, Mode::Search)),
            (
                "grep -rn needle src/",
                Profile::new(Family::Grep, Mode::Search),
            ),
            ("ls -la", Profile::new(Family::Ls, Mode::List)),
            (
                "find . -name needle",
                Profile::new(Family::Find, Mode::List),
            ),
            ("docker ps", Profile::new(Family::Docker, Mode::List)),
            (
                "docker logs container",
                Profile::new(Family::Docker, Mode::Log),
            ),
            ("podman images", Profile::new(Family::Podman, Mode::List)),
        ] {
            assert_eq!(classify(command), Some(profile), "{command}");
        }
        for command in [
            "cd /app && cd src && cargo test",
            "cd /app && cargo test && echo ok",
            "cd /app && cargo test | cat",
            "cd /app && cargo test 2>&1",
            "cd /app && cargo test; true",
            "cd /app && unknown command",
            "cd /app && npx other-runner",
            "cd -- /app && cargo test",
            "cd - && cargo test",
            "cd /app; false && cargo test",
            "cd /app || true && cargo test",
            "cd $(pwd) && cargo test",
            "cd \"/app\" && cargo test",
            "cd  /app && cargo test",
            "cd /app &&  cargo test",
            "cd /app && ",
            "cd /app && npx mocha test/*.js > output.log",
            "cargo test | cat",
            "cargo test; true",
            "cargo test && echo ok",
            "cargo test || true",
            "cargo test > output.log",
            "cargo test < input",
            "cargo test $(true)",
            "cargo test `true`",
            "cargo test --workspace\ncargo build",
            "cargo test\n",
            " cargo test",
            "cargo  test",
            "cargo test ",
            "cargo test --features \"foo bar\"",
            "cargo test *",
            "cargo test # comment",
            "cargo test \\",
            "cargo test -- --test-threads=1; rm -rf target",
            "env RUST_BACKTRACE=1 cargo test",
            "cargo run -- test",
            "cargo build-script test",
            "cargo test\t--workspace",
            "cargo +nightly",
            "npm test | cat",
            "npm test && npm run build",
            "git status; rm -rf target",
            "pytest --ignore=\"a b\"",
            "pytest tests/*",
            "go build ./...",
            "git show HEAD",
            "docker run image",
            "python -c pass",
            "echo hello",
            "rm -rf target",
        ] {
            assert_eq!(classify(command), None, "{command}");
        }
    }

    #[test]
    fn each_family_reduces_noise_and_keeps_diagnostics() {
        let cargo = (0..100)
            .map(|index| format!("test suite::case_{index} ... ok\n"))
            .collect::<String>()
            + "test result: ok. 100 passed\n";
        let npm = "> demo@1.0.0 test\n> jest\n".to_string()
            + &(0..100)
                .map(|index| format!("✓ case_{index} (1 ms)\n"))
                .collect::<String>()
            + "Tests: 100 passed\n";
        let pnpm = (0..100)
            .map(|index| format!("Progress: resolved {index}, reused 0, downloaded 0, added 0\n"))
            .collect::<String>()
            + "Done in 1.2s using pnpm v9.0.0\n";
        let yarn = (0..100)
            .map(|index| format!("[2/4] Fetching packages... {index}\n"))
            .collect::<String>()
            + "Done in 1.2s.\n";
        let bun = (0..100)
            .map(|index| format!("✓ bun case_{index} 1ms\n"))
            .collect::<String>()
            + " 100 pass\n";
        let pytest = (0..100)
            .map(|index| format!("tests/test_case.py::test_{index} PASSED [ {index}%]\n"))
            .collect::<String>()
            + "=== 100 passed in 0.12s ===\n";
        let go = (0..100)
            .map(|index| format!("=== RUN   TestCase{index}\n--- PASS: TestCase{index} (0.00s)\n"))
            .collect::<String>()
            + "ok  example/pkg 0.12s\n";
        let make = (0..100)
            .map(|index| format!("make[1]: Entering directory '/tmp/{index}'\n[ {index}%] Building C object x.c.o\n"))
            .collect::<String>()
            + "make: Nothing to be done for 'all'.\n";
        let git_status = (0..100)
            .map(|_| "(use \"git add <file>...\" to update what will be committed)\n".to_string())
            .collect::<String>()
            + "On branch main\nnothing to commit, working tree clean\n";
        let bounded = (0..1_000)
            .map(|index| format!("content line {index}\n"))
            .collect::<String>();
        let cases = [
            (
                "cargo test",
                cargo,
                "case_99",
                "test result: ok",
                "100 successful test lines",
            ),
            (
                "npm test",
                npm,
                "case_99",
                "Tests: 100 passed",
                "100 successful test lines",
            ),
            (
                "pnpm install",
                pnpm,
                "Progress: resolved 99",
                "Done in 1.2s",
                "100 package install notice lines",
            ),
            (
                "yarn install",
                yarn,
                "[2/4] Fetching packages... 99",
                "Done in 1.2s.",
                "100 package install notice lines",
            ),
            (
                "bun test",
                bun,
                "bun case_99",
                "100 pass",
                "100 successful test lines",
            ),
            (
                "pytest -q",
                pytest,
                "test_99 PASSED",
                "100 passed",
                "100 successful test lines",
            ),
            (
                "go test ./...",
                go,
                "TestCase99",
                "ok  example/pkg",
                "100 successful test lines",
            ),
            (
                "make",
                make,
                "Entering directory '/tmp/99'",
                "Nothing to be done",
                "200 make progress lines",
            ),
            (
                "git status",
                git_status,
                "use \"git add",
                "On branch main",
                "100 git status hint lines",
            ),
            (
                "git diff",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
            (
                "git log --oneline",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
            (
                "rg needle .",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
            (
                "grep -r needle .",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
            (
                "ls -la",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
            (
                "find .",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
            (
                "docker ps",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
            (
                "podman images",
                bounded.clone(),
                "content line 500",
                "content line 999",
                "middle lines omitted",
            ),
        ];
        for (command, original, absent, retained, description) in cases {
            let profile = classify(command).expect(command);
            let mut output = output(original.clone());
            reduce(profile, &mut output, None).expect(command);
            assert!(
                output.stdout.contains("Private raw capture:"),
                "{command}: {}",
                output.stdout
            );
            assert!(
                output.stdout.contains(description),
                "{command}: {}",
                output.stdout
            );
            assert!(
                !output.stdout.contains(absent),
                "{command}: {}",
                output.stdout
            );
            assert!(
                output.stdout.contains(retained),
                "{command}: {}",
                output.stdout
            );
            assert_eq!(output.stderr, "warning: keep stderr", "{command}");
            assert_eq!(output.exit_code, 0, "{command}");
            let path = capture_path(&output.stdout);
            let raw = raw(&path);
            assert_eq!(raw["stdout"], original, "{command}");
            assert_eq!(raw["stderr"], "warning: keep stderr", "{command}");
            cleanup(&path);
        }
    }

    #[test]
    fn package_manager_completion_summaries_stay_visible() {
        for line in ["Done in 1.2s using pnpm v9.0.0\n", "Done in 1.2s.\n"] {
            assert!(!node_install_notice(line), "{line:?}");
        }
        assert!(node_install_notice(
            "Progress: resolved 99, reused 0, downloaded 0, added 0\n"
        ));
    }

    #[test]
    fn node_script_banners_require_a_package_spec_or_single_word() {
        for line in [
            "> demo@1.0.0 test\n",
            "> @scope/demo@1.0.0 test /workspace\n",
            "> jest\n",
        ] {
            assert!(node_script_banner(line), "{line:?}");
        }
        for line in [
            "> two words\n",
            "> two words with more\n",
            "> jest --watch\n",
            "> @scope/demo test\n",
            "> demo@ test\n",
            "> \n",
            ">done\n",
        ] {
            assert!(!node_script_banner(line), "{line:?}");
        }
    }

    #[test]
    fn cmake_progress_accepts_left_padded_percentages() {
        for line in [
            "[ 0%] Building C object CMakeFiles/x.dir/x.c.o\n",
            "[  9%] Linking C executable app\n",
            "[ 10%] Building C object CMakeFiles/y.dir/y.c.o\n",
            "[100%] Linking C executable app\n",
        ] {
            assert!(cmake_progress(line), "{line:?}");
        }
        for line in [
            "[%] Building C object x.c.o\n",
            "[  %] Linking C executable app\n",
            "[ 10%] Built target app\n",
            "[ 10%] Scanning dependencies\n",
        ] {
            assert!(!cmake_progress(line), "{line:?}");
        }
    }

    #[test]
    fn failures_truncated_oversized_and_unknown_outputs_stay_unchanged() {
        let original = (0..100)
            .map(|index| format!("test suite::case_{index} ... ok\n"))
            .collect::<String>();
        for (exit_code, truncated, stdout) in [
            (1, false, original.clone()),
            (0, true, original.clone()),
            (0, false, "x".repeat(MAX_INPUT_BYTES + 1)),
        ] {
            let mut output = ExecutionOutput {
                stdout: stdout.clone(),
                stderr: "error".into(),
                exit_code,
                truncated,
            };
            reduce(classify("cargo test").unwrap(), &mut output, None).unwrap();
            assert_eq!(output.stdout, stdout);
            assert_eq!(output.stderr, "error");
            assert_eq!(output.exit_code, exit_code);
        }
    }

    #[test]
    fn control_sequences_and_carriage_returns_are_removed_and_recoverable() {
        let original = "\x1b[31mred\x1b[0m\n\
                        \x1b]8;;https://example.invalid\x1b\\link\x1b]8;;\x1b\\\n\
                        progress 1\rprogress 2\rDone\n\
                        \x1b[?25l\x07\x08\x00\tindented\n";
        let mut output = output(original);
        reduce(classify("pytest -q").unwrap(), &mut output, None).unwrap();
        assert!(!output.stdout.contains('\x1b'));
        assert!(!output.stdout.contains('\r'));
        // Newlines are retained and tabs are normalized to spaces; no other
        // control character may remain visible.
        assert!(
            !output
                .stdout
                .chars()
                .any(|ch| ch != '\n' && ch != '\t' && ch.is_control())
        );
        assert!(output.stdout.contains("red"));
        assert!(output.stdout.contains("link"));
        assert!(output.stdout.contains("Done"));
        assert!(output.stdout.contains(" indented"));
        assert!(output.stdout.contains("terminal control sequences"));
        let path = capture_path(&output.stdout);
        assert_eq!(raw(&path)["stdout"], original);
        cleanup(&path);
    }

    #[test]
    fn visible_output_and_recovery_are_bounded() {
        // Stay below the reduction gate while still exceeding both the visible
        // line and byte bounds.
        let original = (0..4_000)
            .map(|index| format!("line {index:05} {}\n", "x".repeat(200)))
            .collect::<String>();
        assert!(original.len() < MAX_INPUT_BYTES);
        for (command, budget) in [
            ("rg needle .", MAX_VISIBLE_BYTES),
            ("cargo test", MAX_TEST_VISIBLE_BYTES),
        ] {
            let mut output = output(original.clone());
            reduce(classify(command).unwrap(), &mut output, None).unwrap();
            assert!(output.stdout.len() <= budget, "{}", output.stdout.len());
            assert!(
                output.stdout.contains("lines omitted") || output.stdout.contains("bytes omitted")
            );
            assert!(output.stdout.contains("Private raw capture:"));
            let path = capture_path(&output.stdout);
            assert_eq!(raw(&path)["stdout"], original);
            cleanup(&path);
        }
    }

    #[test]
    fn small_reductions_do_not_lose_context_for_no_benefit() {
        let original = "test suite::case ... ok\n";
        let mut output = output(original);
        reduce(classify("cargo test").unwrap(), &mut output, None).unwrap();
        assert_eq!(output.stdout, original);
    }

    #[test]
    fn build_reduction_keeps_diagnostics_and_never_claims_failure_success() {
        let original = (0..20)
            .map(|index| format!("   Compiling crate_{index} v0.1.0\n"))
            .collect::<String>()
            + "warning: unused value\n  --> src/lib.rs:1:1\n    Finished `dev` profile target(s) in 1.0s\n";
        let mut output = ExecutionOutput {
            stdout: original,
            stderr: "warning: keep stderr".into(),
            exit_code: 0,
            truncated: false,
        };
        reduce(classify("cargo build").unwrap(), &mut output, None).unwrap();
        assert!(!output.stdout.contains("Compiling crate_0"));
        assert!(!output.stdout.contains("Compiling crate_19"));
        assert!(output.stdout.contains("warning: unused value"));
        assert!(output.stdout.contains("src/lib.rs:1:1"));
        assert!(output.stdout.contains("Finished"));
        assert!(output.stdout.contains("20 cargo progress lines"));
        assert_eq!(output.stderr, "warning: keep stderr");
        assert_eq!(output.exit_code, 0);
        let path = capture_path(&output.stdout);
        cleanup(&path);

        let failed = "error[E0001]: failure\n   Compiling alpha v0.1.0\n";
        let mut output = ExecutionOutput {
            stdout: failed.into(),
            stderr: String::new(),
            exit_code: 1,
            truncated: false,
        };
        reduce(classify("cargo build").unwrap(), &mut output, None).unwrap();
        assert_eq!(output.stdout, failed);
        assert_eq!(output.exit_code, 1);
    }

    #[test]
    fn retains_failures_unknown_lines_and_raw_private_evidence() {
        let original = (0..100)
            .map(|index| format!("test suite::case_{index} ... ok\n"))
            .collect::<String>()
            + "unknown detail\ntest odd name ... ok\ntest src/lib.rs - example (line 4) ... ok\ntest result: ok. 100 passed\n";
        let mut output = ExecutionOutput {
            stdout: original.clone(),
            stderr: "warning: keep me".into(),
            exit_code: 0,
            truncated: false,
        };
        reduce(classify("cargo test").unwrap(), &mut output, None).unwrap();
        assert!(output.stdout.len() < original.len());
        assert!(output.stdout.contains("unknown detail"));
        assert!(output.stdout.contains("test odd name ... ok"));
        assert!(!output.stdout.contains("case_99"));
        assert!(output.stdout.contains("test result: ok"));
        assert_eq!(output.stderr, "warning: keep me");
        assert_eq!(output.exit_code, 0);
        let reference = capture_path(&output.stdout);
        let raw = raw(&reference);
        assert_eq!(raw["stdout"], original);
        assert_eq!(raw["stderr"], "warning: keep me");
        assert_eq!(raw["exit_code"], 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&reference).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        cleanup(&reference);
    }

    #[test]
    #[cfg(unix)]
    fn recovery_capture_uses_host_storage_but_returns_the_tool_visible_path() {
        use std::os::unix::fs::PermissionsExt;
        let host = tempfile::tempdir().unwrap();
        let visible = std::path::Path::new("/output");
        let original = (0..100)
            .map(|i| format!("test suite::case_{i} ... ok\n"))
            .collect::<String>();
        let mut output = output(original.clone());
        reduce(
            classify("cargo test").unwrap(),
            &mut output,
            Some((host.path(), visible)),
        )
        .unwrap();
        let reference = capture_path(&output.stdout);
        assert!(reference.starts_with(visible));
        assert!(
            reference
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("spore-reduced-")
        );
        assert!(!output.stdout.contains(host.path().to_str().unwrap()));
        let path = host.path().join(reference.strip_prefix(visible).unwrap());
        assert_eq!(raw(&path)["stdout"], original);
        assert_eq!(raw(&path)["stderr"], "warning: keep stderr");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[test]
    fn missing_capture_storage_does_not_fall_back_to_host_tmp_or_change_output() {
        let host = tempfile::tempdir().unwrap();
        let missing = host.path().join("missing");
        let original = (0..100)
            .map(|i| format!("test suite::case_{i} ... ok\n"))
            .collect::<String>();
        let mut output = output(original.clone());
        assert!(
            reduce(
                classify("cargo test").unwrap(),
                &mut output,
                Some((&missing, std::path::Path::new("/output")))
            )
            .is_err()
        );
        assert_eq!(output.stdout, original);
        assert_eq!(output.stderr, "warning: keep stderr");
        assert!(!missing.exists());
    }

    #[test]
    fn test_progress_and_doc_passes_are_reduced_together() {
        let original = (0..20)
            .map(|index| format!("   Compiling dependency_{index} v0.1.0\n"))
            .collect::<String>()
            + "    Finished `test` profile target(s) in 1.0s\n     Running unittests src/lib.rs\nrunning 3 tests\ntest alpha::one ... ok\ntest alpha::two ... ok\ntest src/lib.rs - example (line 4) ... ok\n\ntest result: ok. 3 passed; 0 failed\n";
        let mut output = ExecutionOutput {
            stdout: original.clone(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        };
        reduce(classify("cargo test").unwrap(), &mut output, None).unwrap();
        assert!(
            output
                .stdout
                .contains("3 successful test lines and 20 cargo progress lines")
        );
        assert!(output.stdout.contains("Running unittests src/lib.rs"));
        assert!(output.stdout.contains("test result: ok"));
        assert!(!output.stdout.contains("alpha::one"));
        assert!(!output.stdout.contains("src/lib.rs - example"));
        assert!(!output.stdout.contains("dependency_19"));
        let reference = capture_path(&output.stdout);
        let raw = raw(&reference);
        assert_eq!(raw["stdout"], original);
        cleanup(&reference);
    }
}
