//! Narrow supporting-text allowlist. Intentionally smaller than upstream
//! supporting trees: no executable script or arbitrary asset file.
pub(crate) const MAX_TEXT: usize = 64 * 1024;
pub(crate) const MAX_DEPTH: usize = 4;
pub(crate) const MAX_VISITS: usize = 1024;
pub(crate) const MAX_FILES: usize = 128;

pub(crate) fn safe_component(s: &str) -> bool {
    if s.is_empty()
        || s.len() > 80
        || s.starts_with('.')
        || s.ends_with('.')
        || s.contains("..")
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return false;
    }
    let folded = s.to_ascii_lowercase();
    ![
        "secret",
        "credential",
        "password",
        "token",
        "private_key",
        "private-key",
        "privatekey",
        "api_key",
        "api-key",
        "apikey",
        "id_rsa",
        "id_ed25519",
        "auth",
        "skill.md",
        "catalog",
        "provenance",
    ]
    .iter()
    .any(|p| folded.contains(p))
}
pub(crate) fn safe_path(path: &str) -> bool {
    if path.len() > 256 {
        return false;
    }
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() < 2
        || parts.len() > MAX_DEPTH
        || !matches!(parts[0], "references" | "templates")
        || !parts.iter().all(|p| safe_component(p))
    {
        return false;
    }
    let name = parts.last().unwrap();
    let extension = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    matches!(extension, "md" | "txt")
        || parts[0] == "templates" && matches!(extension, "yaml" | "yml" | "json")
}
/// Conservative guard for modern text credentials. This is not a complete
/// secret detector. Explicit owner review remains the actual access boundary.
pub(crate) fn safe_text(s: &str) -> bool {
    if s.len() > MAX_TEXT
        || s.contains('\0')
        || s.chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\''))
        .collect();
    if [
        "-----begin private key",
        "-----begin rsa private key",
        "-----begin openssh private key",
        "authorization: bearer ",
        "aws_secret_access_key",
        "aws_access_key_id",
        "password:",
        "password=",
        "api_key:",
        "api_key=",
        "api-key:",
        "api-key=",
        "apikey:",
        "apikey=",
        "secret:",
        "secret=",
        "token:",
        "token=",
    ]
    .iter()
    .any(|p| lower.contains(p) || compact.contains(&p.replace(' ', "")))
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reviewed_supporting_text_upstream_path_subset() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/supporting_text_upstream.json"
        ))
        .unwrap();
        let rows = fixture["cases"].as_array().unwrap();
        assert!(rows.len() >= 90);
        for row in rows {
            let actual = safe_path(row["path"].as_str().unwrap());
            assert_eq!(Some(actual), row["native_expected"].as_bool(), "case {row}");
            if actual {
                assert_eq!(row["upstream_accept"].as_bool(), Some(true));
            }
        }
    }
    #[test]
    fn reviewed_supporting_text_content_bounds_and_credential_hints() {
        assert!(safe_text("# Notes\n- safe example true"));
        for value in [
            "password : \"synthetic\"",
            "API_KEY = 'synthetic'",
            // Synthetic PEM opening marker only; no key body or private material.
            concat!("-----BEGIN ", "PRIVATE KEY", "-----"),
            "Authorization: Bearer synthetic",
            "token : synthetic",
            "a\0b",
        ] {
            assert!(!safe_text(value), "{value}");
        }
        assert!(!safe_text(&"x".repeat(MAX_TEXT + 1)));
    }
}
