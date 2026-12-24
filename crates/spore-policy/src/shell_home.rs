//! Expand unquoted user-home paths without replacing a shell's private HOME.
use std::path::Path;
use tree_sitter::{Node, Parser};

pub(crate) fn expand_tilde(script: &str, home: &Path) -> Result<String, String> {
    if !home.is_absolute() {
        return Err("user home must be absolute".into());
    }
    let home = home.to_str().ok_or("user home must be UTF-8")?;
    if home.contains('\0') {
        return Err("user home contains NUL".into());
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .map_err(|_| "shell parser unavailable")?;
    let tree = parser
        .parse(script, None)
        .ok_or("shell parser unavailable")?;
    // Do not reinterpret malformed syntax; let the shell report its own error.
    if tree.root_node().has_error() {
        return Ok(script.into());
    }
    let mut positions = Vec::new();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        // A quoted literal and here-document content must not be rewritten.
        // Command substitutions inside double quotes are visited separately below.
        match node.kind() {
            "raw_string" | "ansi_c_string" | "comment" | "heredoc_body" => continue,
            "string" => {
                substitutions(node, &mut pending);
                continue;
            }
            "word" => {
                let text = &script[node.byte_range()];
                let eligible = node.parent().is_none_or(|parent| {
                    parent.kind() != "concatenation"
                        || (parent.start_byte() == node.start_byte()
                            && (text.starts_with("~/") || parent.end_byte() == node.end_byte()))
                });
                if eligible && (text == "~" || text.starts_with("~/")) {
                    positions.push(node.start_byte());
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    positions.sort_unstable();
    positions.dedup();
    let quoted = format!("'{}'", home.replace('\'', "'\\''"));
    let mut output = script.to_owned();
    for position in positions.into_iter().rev() {
        output.replace_range(position..position + 1, &quoted);
    }
    Ok(output)
}

fn substitutions<'a>(node: Node<'a>, output: &mut Vec<Node<'a>>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "command_substitution" {
            output.push(child);
        } else if child.kind() != "raw_string" {
            substitutions(child, output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_bare_and_slash_paths_but_preserves_literals_and_other_users() {
        let script = "printf '%s\\n' ~ ~/repo '~' \"~/literal\" foo~ ~other/repo \\~ # ~/comment\ncat <<'EOF'\n~/literal\nEOF\n";
        let actual = expand_tilde(script, Path::new("/home/user")).unwrap();
        assert_eq!(
            actual,
            "printf '%s\\n' '/home/user' '/home/user'/repo '~' \"~/literal\" foo~ ~other/repo \\~ # ~/comment\ncat <<'EOF'\n~/literal\nEOF\n"
        );
    }

    #[test]
    fn concatenated_words_only_expand_an_unquoted_initial_home_prefix() {
        let script = "printf '%s' ~\"literal\" \"prefix\"~/literal ~/\"with spaces\"";
        assert_eq!(
            expand_tilde(script, Path::new("/home/user")).unwrap(),
            "printf '%s' ~\"literal\" \"prefix\"~/literal '/home/user'/\"with spaces\""
        );
    }

    #[test]
    fn expands_substitutions_and_redirects_without_rewriting_quoted_text() {
        assert_eq!(
            expand_tilde(
                "echo \"literal ~ $(printf '%s' ~/repo)\"; cat < ~/input",
                Path::new("/home/user")
            )
            .unwrap(),
            "echo \"literal ~ $(printf '%s' '/home/user'/repo)\"; cat < '/home/user'/input"
        );
    }

    #[test]
    fn expansion_is_one_literal_even_with_shell_metacharacters_in_the_home() {
        let home = "/home/user's space;$(false)";
        let command = expand_tilde("printf '%s\\n' ~ ~/repo \"$HOME\"", Path::new(home)).unwrap();
        let output = std::process::Command::new("/bin/bash")
            .args(["-c", &command])
            .env_clear()
            .env("HOME", "/private-shell-home")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{home}\n{home}/repo\n/private-shell-home\n")
        );
    }

    #[test]
    fn invalid_home_is_rejected_and_invalid_shell_syntax_is_unchanged() {
        assert!(expand_tilde("echo ~", Path::new("relative")).is_err());
        assert_eq!(
            expand_tilde("echo 'unfinished ~", Path::new("/home/user")).unwrap(),
            "echo 'unfinished ~"
        );
    }
}
