//! The four path lists behind the Settings submenu.
//!
//! One edit arrives as a list name, an action, and an optional row. The module
//! validates the change and saves the whole file, so a refused row leaves the
//! previous file intact. Only the settings client calls it; agent tools cannot
//! reach it, and the file itself is denied to an agent write.
use spore_policy::deny_paths::{DenyPaths, FILE_NAME, MAX_ROWS, load, save};
use std::path::Path;

/// One of the four editable lists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum List {
    DenyRead,
    DenyWrite,
    AllowExceptions,
    WritableRoots,
}

impl List {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "deny_read" => Self::DenyRead,
            "deny_write" => Self::DenyWrite,
            "allow_exceptions" => Self::AllowExceptions,
            "writable_roots" => Self::WritableRoots,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::DenyRead => "deny_read",
            Self::DenyWrite => "deny_write",
            Self::AllowExceptions => "allow_exceptions",
            Self::WritableRoots => "writable_roots",
        }
    }

    fn rows(self, paths: &mut DenyPaths) -> &mut Vec<String> {
        match self {
            Self::DenyRead => &mut paths.deny_read,
            Self::DenyWrite => &mut paths.deny_write,
            Self::AllowExceptions => &mut paths.allow_exceptions,
            Self::WritableRoots => &mut paths.writable_roots,
        }
    }

    fn read(self, paths: &DenyPaths) -> &[String] {
        match self {
            Self::DenyRead => &paths.deny_read,
            Self::DenyWrite => &paths.deny_write,
            Self::AllowExceptions => &paths.allow_exceptions,
            Self::WritableRoots => &paths.writable_roots,
        }
    }
}

/// The lists as the settings page shows them.
pub fn current(state_dir: &Path) -> DenyPaths {
    // A damaged file fails closed to the defaults, never to an empty list.
    load(state_dir).unwrap_or_default()
}

/// A notice for a state the user should see. Not an error.
pub fn warning(paths: &DenyPaths, list: List) -> Option<String> {
    match list {
        List::DenyRead if paths.deny_read.is_empty() => {
            Some("deny_read is empty: no path is permanently denied in any approval mode".into())
        }
        List::AllowExceptions => {
            let useful = paths
                .allow_exceptions
                .iter()
                .any(|row| paths.deny_read.iter().any(|denied| denied == row));
            (!paths.allow_exceptions.is_empty() && !useful).then(|| {
                "every exception matches no deny_read row, so no exception has an effect".into()
            })
        }
        _ => None,
    }
}

/// What one edit asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Add,
    Update,
    Delete,
    Reset,
}

impl Action {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "add" => Self::Add,
            "update" => Self::Update,
            "delete" => Self::Delete,
            "reset" => Self::Reset,
            _ => return None,
        })
    }
}

/// Expand a leading `~/` to the host home. Every other row is returned as
/// written, so a pattern keeps its own syntax.
fn expand_home(row: &str, home: Option<&Path>) -> Result<String, String> {
    let Some(rest) = row.strip_prefix("~/") else {
        return Ok(row.to_owned());
    };
    let home = home
        .filter(|home| home.is_absolute())
        .ok_or("HOME is not set, so `~/` cannot be expanded")?;
    Ok(home.join(rest).display().to_string())
}

/// The host home used to expand a typed `~/` row.
fn host_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(std::path::PathBuf::from)
}

/// Check one new row for the list it belongs to.
fn validate_row(list: List, row: &str) -> Result<String, String> {
    let trimmed = row.trim();
    if trimmed.is_empty() {
        return Err("the row is empty; type a path or pattern".into());
    }
    if trimmed != row {
        return Err("the row has leading or trailing spaces".into());
    }
    if row.len() > spore_policy::deny_paths::MAX_PATTERN_BYTES {
        return Err(format!(
            "the row is longer than {} bytes",
            spore_policy::deny_paths::MAX_PATTERN_BYTES
        ));
    }
    if row.contains('\0') || row.chars().any(char::is_control) {
        return Err("the row contains a control character".into());
    }
    if list == List::WritableRoots {
        // A typed `~/Projects` is what a user writes. Store the absolute path,
        // so the row and the mount name one directory.
        let row = expand_home(row, host_home().as_deref())?;
        let path = Path::new(row.as_str());
        if !path.is_absolute() {
            return Err("a writable root must be an absolute path".into());
        }
        if !path.is_dir() {
            if crate::config::DANGEROUS_WRITABLE_ROOTS
                .iter()
                .any(|refused| path == Path::new(refused))
            {
                return Err(format!("this writable root is refused: {row}"));
            }
            return Err(format!(
                "a writable root must be an existing directory: {row}"
            ));
        }
        let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if crate::config::DANGEROUS_WRITABLE_ROOTS
            .iter()
            .any(|refused| resolved == Path::new(refused))
        {
            return Err(format!(
                "this writable root is refused: {}",
                resolved.display()
            ));
        }
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        if home.as_ref().is_some_and(|home| &resolved == home) {
            return Err("the whole home directory cannot be a writable root".into());
        }
        return Ok(row);
    }
    // The other lists hold glob patterns. The policy validator owns that rule.
    spore_policy::deny_paths::validate_rows("row", &[row.to_owned()])?;
    Ok(row.to_owned())
}

/// Apply one edit and return the new lists. An error leaves the file untouched.
pub fn edit(
    state_dir: &Path,
    list: List,
    action: Action,
    index: Option<usize>,
    value: Option<&str>,
) -> Result<DenyPaths, String> {
    let mut paths = current(state_dir);
    if action == Action::Reset {
        paths = DenyPaths::default();
        save(state_dir, &paths).map_err(|error| format!("the lists were not saved: {error}"))?;
        return Ok(paths);
    }
    let rows = list.rows(&mut paths);
    match action {
        Action::Add => {
            let row = validate_row(list, value.unwrap_or_default())?;
            if rows.iter().any(|existing| existing == &row) {
                return Err(format!("this row already exists in {}: {row}", list.name()));
            }
            if rows.len() >= MAX_ROWS {
                return Err(format!(
                    "{} already has {MAX_ROWS} rows, the maximum",
                    list.name()
                ));
            }
            rows.push(row);
        }
        Action::Update => {
            let index = index.ok_or_else(|| "no row is selected".to_string())?;
            let row = validate_row(list, value.unwrap_or_default())?;
            if rows
                .iter()
                .enumerate()
                .any(|(position, existing)| position != index && existing == &row)
            {
                return Err(format!("this row already exists in {}: {row}", list.name()));
            }
            let slot = rows
                .get_mut(index)
                .ok_or_else(|| "the selected row no longer exists".to_string())?;
            *slot = row;
        }
        Action::Delete => {
            let index = index.ok_or_else(|| "no row is selected".to_string())?;
            if index >= rows.len() {
                return Err("the selected row no longer exists".into());
            }
            rows.remove(index);
        }
        Action::Reset => {}
    }
    save(state_dir, &paths).map_err(|error| format!("the lists were not saved: {error}"))?;
    Ok(paths)
}

/// Report overlapping access rules without changing their precedence.
/// A conflict describes an overlap, not necessarily an entirely unusable root.
pub fn conflicts(paths: &DenyPaths, home: &Path) -> serde_json::Value {
    use serde_json::json;
    use spore_policy::deny_paths::{Access, DenyMatcher, Verdict};
    let mut result = Vec::new();
    let literal = |row: &str| -> Option<std::path::PathBuf> {
        let expanded = expand_home(row, Some(home)).ok()?;
        let text = expanded.strip_suffix("/**").unwrap_or(&expanded);
        if text.contains(['*', '?', '[', ']', '{', '}', '\\']) {
            return None;
        }
        let path = Path::new(text);
        path.is_absolute()
            .then(|| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
    };
    for (target_list, targets) in [
        (List::WritableRoots, &paths.writable_roots),
        (List::AllowExceptions, &paths.allow_exceptions),
    ] {
        for (target_index, target) in targets.iter().enumerate() {
            for (deny_list, denied) in [
                (List::DenyRead, &paths.deny_read),
                (List::DenyWrite, &paths.deny_write),
            ] {
                // Exceptions only lift read denials. A write denial is an
                // independent control, not a conflicting grant of write access.
                if target_list == List::AllowExceptions {
                    continue;
                }
                for (deny_index, rule) in denied.iter().enumerate() {
                    let root = literal(target);
                    let base = literal(rule);
                    let root_denied;
                    let overlap = match (&root, &base) {
                        (Some(root), Some(base)) => {
                            root_denied = root.starts_with(base);
                            root_denied || base.starts_with(root)
                        }
                        _ => {
                            let mut single = DenyPaths {
                                deny_read: Vec::new(),
                                deny_write: vec![rule.clone()],
                                allow_exceptions: Vec::new(),
                                writable_roots: Vec::new(),
                            };
                            // The same matcher owns glob syntax and home expansion.
                            let forward = root.as_ref().is_some_and(|root| {
                                DenyMatcher::new(&single, home).is_ok_and(|matcher| {
                                    matches!(
                                        matcher.check(root, Access::Write),
                                        Verdict::Denied { .. }
                                    )
                                })
                            });
                            root_denied = forward;
                            single.deny_write = vec![target.clone()];
                            forward
                                || base.as_ref().is_some_and(|base| {
                                    DenyMatcher::new(&single, home).is_ok_and(|matcher| {
                                        matches!(
                                            matcher.check(base, Access::Write),
                                            Verdict::Denied { .. }
                                        )
                                    })
                                })
                                || target == rule
                        }
                    };
                    // A glob may overlap only below a root, without matching
                    // the root itself. Do not silently miss that case. Prefixes
                    // conservatively identify possible intersections without
                    // enumerating private files or expanding unbounded globs.
                    let prefix = |row: &str| -> Option<std::path::PathBuf> {
                        let expanded = expand_home(row, Some(home)).ok()?;
                        let wildcard = expanded.find(['*', '?', '[', ']', '{', '}', '\\'])?;
                        let head = &expanded[..wildcard];
                        let end = head.rfind('/')?;
                        let path = Path::new(if end == 0 { "/" } else { &head[..end] });
                        path.is_absolute()
                            .then(|| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
                    };
                    let possible = !overlap && {
                        let left = root.clone().or_else(|| prefix(target));
                        let right = base.clone().or_else(|| prefix(rule));
                        match (left, right) {
                            (Some(left), Some(right)) => {
                                left.starts_with(&right) || right.starts_with(&left)
                            }
                            // Relative globs can match suffixes anywhere below a root.
                            _ => true,
                        }
                    };
                    if !overlap && !possible {
                        continue;
                    }
                    // A blocking diagnostic means the root itself is denied.
                    // It does not assert that a glob denies every descendant.
                    let partial = !root_denied;
                    let kind = if possible {
                        "possible"
                    } else if partial {
                        "partial"
                    } else {
                        "blocking"
                    };
                    let message = format!(
                        "{}{}overlap: {} wins over {} ({rule})",
                        if possible { "possible " } else { "" },
                        if partial { "partial " } else { "" },
                        deny_list.name(),
                        target_list.name()
                    );
                    result.push(json!({
                        "winner_list": deny_list.name(), "winner_index": deny_index,
                        "shadowed_list": target_list.name(), "shadowed_index": target_index,
                        "message": message, "kind": kind,
                    }));
                }
            }
        }
    }
    json!(result)
}

/// The file the lists live in.
pub fn file_path(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join(FILE_NAME)
}

/// Rows for one list, as plain text for a client.
pub fn rows(paths: &DenyPaths, list: List) -> Vec<String> {
    list.read(paths).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_tilde_row_expands_to_an_absolute_path() {
        let home = Path::new("/home/someone");
        assert_eq!(
            expand_home("~/Projects", Some(home)).unwrap(),
            "/home/someone/Projects"
        );
        assert_eq!(
            expand_home("/absolute/path", Some(home)).unwrap(),
            "/absolute/path",
            "a row without `~/` is returned as written"
        );
        assert!(
            expand_home("~/Projects", None).is_err(),
            "an unset HOME refuses the row instead of guessing"
        );
        assert_eq!(
            expand_home("~", Some(home)).unwrap(),
            "~",
            "a bare tilde is not a home path"
        );
    }
}
