//! Shared model-facing core arguments. Native operations keep their own strict
//! validation and receipt checks; aliases must never overwrite one another.
use serde_json::{Map, Value, json};
use spore_policy::ExecutionError;

pub(crate) const READ_LINE_CAP: u64 = 2_000;
pub(crate) const MAX_READ_FILES: usize = 16;

fn read_properties(map: &mut Map<String, Value>) -> Result<(), ExecutionError> {
    if map
        .keys()
        .any(|key| !matches!(key.as_str(), "path" | "offset" | "limit"))
    {
        return Err(ExecutionError::Denied(
            "read accepts path, offset, and limit, or a files[] array".into(),
        ));
    }
    if !map.get("path").is_some_and(Value::is_string) {
        return Err(ExecutionError::Denied(
            "read requires a string path in each entry".into(),
        ));
    }
    for field in ["offset", "limit"] {
        if let Some(value) = map.get(field) {
            let value = value.as_u64().filter(|n| *n > 0).ok_or_else(|| {
                ExecutionError::Denied(format!("{field} must be a positive whole number"))
            })?;
            if field == "limit" {
                map.insert(field.into(), json!(value.min(READ_LINE_CAP)));
            }
        }
    }
    Ok(())
}

pub(crate) fn arguments(name: &str, mut arguments: Value) -> Result<Value, ExecutionError> {
    let map = arguments
        .as_object_mut()
        .ok_or_else(|| ExecutionError::Denied("tool arguments must be an object".into()))?;
    match name {
        "read" => {
            if map.contains_key("files") {
                if map.len() != 1 || map.contains_key("path") {
                    return Err(ExecutionError::Denied(
                        "read accepts either path or files[], not both".into(),
                    ));
                }
                let files = map
                    .get_mut("files")
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| {
                        ExecutionError::Denied("files must be an array of read entries".into())
                    })?;
                if files.is_empty() || files.len() > MAX_READ_FILES {
                    return Err(ExecutionError::Denied(format!(
                        "files must contain between 1 and {MAX_READ_FILES} entries"
                    )));
                }
                for entry in files {
                    let entry = entry.as_object_mut().ok_or_else(|| {
                        ExecutionError::Denied("each files entry must be an object".into())
                    })?;
                    read_properties(entry)?;
                }
                return Ok(arguments);
            }
            for field in ["offset", "limit"] {
                if let Some(value) = map.get(field) {
                    let value = value.as_u64().filter(|n| *n > 0).ok_or_else(|| {
                        ExecutionError::Denied(format!("{field} must be a positive whole number"))
                    })?;
                    if field == "limit" {
                        map.insert(field.into(), json!(value.min(READ_LINE_CAP)));
                    }
                }
            }
        }
        "bash" => {
            if map.contains_key("timeout") && map.contains_key("timeout_ms") {
                return Err(ExecutionError::Denied(
                    "use timeout (seconds) or timeout_ms, not both".into(),
                ));
            }
            if let Some(timeout) = map.remove("timeout") {
                let milliseconds = timeout
                    .as_u64()
                    .filter(|n| *n > 0)
                    .and_then(|seconds| seconds.checked_mul(1000))
                    .ok_or_else(|| {
                        ExecutionError::Denied(
                            "timeout must be positive whole seconds within the supported range"
                                .into(),
                        )
                    })?;
                map.insert("timeout_ms".into(), json!(milliseconds));
            }
        }
        "edit" => {
            edit(map)?;
            if let Some(files) = map.get_mut("files").and_then(Value::as_array_mut) {
                for file in files {
                    if let Some(file) = file.as_object_mut() {
                        edit(file)?;
                    }
                }
            }
        }
        "search" => {
            let allowed = [
                "path",
                "query",
                "queries",
                "kind",
                "limit",
                "include",
                "exclude",
                "regex",
                "case_insensitive",
                "context",
                "files_only",
            ];
            if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
                return Err(ExecutionError::Denied(format!(
                    "unexpected search field {key:?}"
                )));
            }
            if map.contains_key("query") && map.contains_key("queries") {
                return Err(ExecutionError::Denied(
                    "search accepts query or queries[], not both".into(),
                ));
            }
            let kind_is_files =
                map.get("kind").and_then(Value::as_str).unwrap_or("text") == "files";
            if let Some(query) = map.get("query") {
                let query = query.as_str().ok_or_else(|| {
                    ExecutionError::Denied("search query must be a string".into())
                })?;
                if query.len() > 1024 || query.contains(['\n', '\r', '\0']) {
                    return Err(ExecutionError::Denied(
                        "search query must be at most 1024 bytes without control characters".into(),
                    ));
                }
                if query.is_empty() && !kind_is_files {
                    return Err(ExecutionError::Denied(
                        "search query must not be empty".into(),
                    ));
                }
            }
            if let Some(queries) = map.get("queries") {
                let queries = queries.as_array().ok_or_else(|| {
                    ExecutionError::Denied("search queries must be an array of strings".into())
                })?;
                if queries.is_empty() || queries.len() > 16 {
                    return Err(ExecutionError::Denied(
                        "search queries must contain between 1 and 16 patterns".into(),
                    ));
                }
                for query in queries {
                    let query = query.as_str().ok_or_else(|| {
                        ExecutionError::Denied("search queries must be strings".into())
                    })?;
                    if query.is_empty() {
                        return Err(ExecutionError::Denied(
                            "search query must not be empty".into(),
                        ));
                    }
                    if query.len() > 1024 || query.contains(['\n', '\r', '\0']) {
                        return Err(ExecutionError::Denied(
                            "search query must be at most 1024 bytes without control characters"
                                .into(),
                        ));
                    }
                }
            }
            let kind = map.get("kind").and_then(Value::as_str).unwrap_or("text");
            if !matches!(kind, "files" | "text" | "declarations") {
                return Err(ExecutionError::Denied(
                    "search kind must be files, text, or declarations".into(),
                ));
            }
            if !map.contains_key("query") && !map.contains_key("queries") && kind != "files" {
                return Err(ExecutionError::Denied(
                    "search requires query or queries[]".into(),
                ));
            }
            if let Some(limit) = map.get("limit")
                && limit.as_u64().filter(|limit| *limit > 0).is_none()
            {
                return Err(ExecutionError::Denied(
                    "search limit must be a positive whole number".into(),
                ));
            }
            if let Some(context) = map.get("context")
                && context.as_u64().filter(|context| *context <= 20).is_none()
            {
                return Err(ExecutionError::Denied(
                    "search context must be between 0 and 20".into(),
                ));
            }
        }
        _ => {}
    }
    Ok(arguments)
}

fn edit(map: &mut Map<String, Value>) -> Result<(), ExecutionError> {
    let has_single = map.contains_key("old_text") || map.contains_key("new_text");
    let Some(edits) = map.get_mut("edits").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let mut camel_case = false;
    for edit in edits.iter_mut() {
        let Some(edit) = edit.as_object_mut() else {
            continue;
        };
        for (from, to) in [("oldText", "old_text"), ("newText", "new_text")] {
            if edit.contains_key(from) && edit.contains_key(to) {
                return Err(ExecutionError::Denied(format!(
                    "edit contains both {from} and {to}; use one spelling"
                )));
            }
            if let Some(value) = edit.remove(from) {
                camel_case = true;
                edit.insert(to.into(), value);
            }
        }
    }
    // The common single empty-file fill uses the host's guarded single edit.
    // Legacy snake_case batch semantics remain unchanged. Unknown fields and
    // conflicting top-level arguments must not disappear during translation.
    let fill = match edits.as_slice() {
        [edit]
            if camel_case
                && !has_single
                && edit["old_text"] == ""
                && edit["new_text"].is_string()
                && edit.as_object().is_some_and(|edit| edit.len() == 2) =>
        {
            Some(edit.clone())
        }
        _ => None,
    };
    if let Some(fill) = fill {
        map.remove("edits");
        map.insert("old_text".into(), fill["old_text"].clone());
        map.insert("new_text".into(), fill["new_text"].clone());
    }
    Ok(())
}
