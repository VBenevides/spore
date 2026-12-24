//! Explicitly agent-visible environment values. This is data, not a shell script.
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

const MAX_BYTES: u64 = 320 * 1024;
const TEMPLATE: &str = "# Values in this file are visible to agents and their commands.\n# Use KEY=value. Restart Spore after changes. No shell expansion occurs.\n# SONAR_TOKEN=replace-with-your-token\n";

pub(crate) fn load(state: &Path) -> io::Result<BTreeMap<String, String>> {
    let path = state.join("environment.env");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => file.write_all(TEMPLATE.as_bytes())?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(&path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(io::Error::other(
            "environment.env must be a regular file, not a symlink",
        ));
    }
    let mut text = String::new();
    std::fs::File::open(&path)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("environment.env exceeds 320 KiB"));
    }
    parse(&text)
}

fn parse(text: &str) -> io::Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let invalid = || {
            io::Error::other(format!(
                "invalid environment.env entry at line {}",
                index + 1
            ))
        };
        let (key, value) = line.split_once('=').ok_or_else(invalid)?;
        let key = key.trim();
        let value = value.trim();
        let value = if value.starts_with(['\'', '"']) {
            let quote = value.as_bytes()[0] as char;
            value
                .strip_prefix(quote)
                .and_then(|v| v.strip_suffix(quote))
                .ok_or_else(invalid)?
        } else {
            value
        };
        if result.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(invalid());
        }
        spore_policy::validate_shared_environment(&result).map_err(|_| invalid())?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_values_without_shell_expansion() {
        let values = parse(
            "# comment\n\nSONAR_TOKEN='a=b#c'\nEMPTY=\nOTHER=\"$HOME $(touch forbidden)\"\r\n",
        )
        .unwrap();
        assert_eq!(values["SONAR_TOKEN"], "a=b#c");
        assert_eq!(values["EMPTY"], "");
        assert_eq!(values["OTHER"], "$HOME $(touch forbidden)");
    }

    #[test]
    fn rejects_invalid_duplicate_and_oversized_entries_without_values_in_errors() {
        for text in [
            "not-an-assignment",
            "1BAD=private",
            "A=private\nA=other",
            "A='private",
            "A=private\0",
        ] {
            let error = parse(text).unwrap_err().to_string();
            assert!(error.contains("line"));
            assert!(!error.contains("private"));
        }
        assert!(parse(&format!("A={}", "x".repeat(4097))).is_err());
        assert!(parse(&(0..65).map(|i| format!("K{i}=x\n")).collect::<String>()).is_err());
    }

    #[test]
    fn creates_private_template_and_preserves_existing_values() {
        let root = tempfile::tempdir().unwrap();
        assert!(load(root.path()).unwrap().is_empty());
        let path = root.path().join("environment.env");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::write(&path, "SONAR_TOKEN=example").unwrap();
        assert_eq!(load(root.path()).unwrap()["SONAR_TOKEN"], "example");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "SONAR_TOKEN=example"
        );
    }

    #[test]
    fn accepts_exact_limits_and_rejects_large_files_and_non_files() {
        let values = parse(&format!("A={}", "x".repeat(4096))).unwrap();
        assert_eq!(values["A"].len(), 4096);
        assert_eq!(
            parse(&(0..64).map(|i| format!("K{i}=x\n")).collect::<String>())
                .unwrap()
                .len(),
            64
        );
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("environment.env");
        std::fs::write(&path, "#".repeat(MAX_BYTES as usize + 1)).unwrap();
        assert!(
            load(root.path())
                .unwrap_err()
                .to_string()
                .contains("320 KiB")
        );
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(load(root.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        std::fs::write(&target, "SONAR_TOKEN=example").unwrap();
        std::os::unix::fs::symlink(target, root.path().join("environment.env")).unwrap();
        assert!(load(root.path()).is_err());
    }
}
