use crate::sessions::Session;
use rand::{RngCore, rngs::OsRng};
use std::{io, path::Path};

const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const NAME_LEN: usize = 8;

fn random_name() -> io::Result<String> {
    // Use fallible OS entropy; do not silently substitute a predictable seed.
    let mut name = String::with_capacity(NAME_LEN);
    let mut bytes = [0u8; 32];
    while name.len() < NAME_LEN {
        OsRng.try_fill_bytes(&mut bytes).map_err(io::Error::other)?;
        // Rejection sampling (248 = 4 * 62) avoids modulo bias.
        for &b in bytes.iter().filter(|&&b| b < 248) {
            if name.len() == NAME_LEN {
                break;
            }
            name.push(ALPHABET[(b % 62) as usize] as char);
        }
    }
    Ok(name)
}
pub(crate) fn create(directory: &Path) -> io::Result<(String, Session)> {
    create_with(directory, random_name)
}
fn create_with(
    directory: &Path,
    mut generate: impl FnMut() -> io::Result<String>,
) -> io::Result<(String, Session)> {
    for _ in 0..32 {
        let name = generate()?;
        match Session::create_new(&directory.join(format!("{name}.jsonl"))) {
            Ok(session) => return Ok((name, session)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not reserve a unique session name after 32 attempts",
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_are_eight_base62_characters() {
        for _ in 0..64 {
            let name = random_name().unwrap();
            assert_eq!(name.len(), 8);
            assert!(name.bytes().all(|b| b.is_ascii_alphanumeric()));
        }
    }
    #[test]
    fn collisions_retry_without_touching_existing_history() {
        let root = tempfile::tempdir().unwrap();
        let first = "Ab3dE9xZ";
        let path = root.path().join(format!("{first}.jsonl"));
        std::fs::write(&path, b"keep existing data").unwrap();
        let mut calls = 0;
        let (name, _session) = create_with(root.path(), || {
            calls += 1;
            Ok(if calls == 1 { first } else { "Qw7Rt2Yk" }.into())
        })
        .unwrap();
        assert_ne!(name, first);
        assert_eq!(calls, 2);
        assert_eq!(std::fs::read(&path).unwrap(), b"keep existing data");
        assert!(create_with(root.path(), || Ok(first.into())).is_err());
        assert!(create_with(&root.path().join("missing"), || Ok(first.into())).is_err());
        assert!(create_with(root.path(), || Err(io::Error::other("entropy unavailable"))).is_err());
    }
}
