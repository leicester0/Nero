//! Exact, single-occurrence skill body replacement. A deliberately narrower
//! subset of the upstream fuzzy patch strategy: no approximation, multi-edit,
//! supporting file path or execution. The caller must pin the reviewed revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchError {
    Invalid,
    NoMatch,
    Ambiguous,
    TooLarge,
}
impl std::fmt::Display for PatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "Patch anchor must be nonblank and replacement must differ",
            Self::NoMatch => "No exact match; view current skill and provide precise text",
            Self::Ambiguous => "Multiple exact matches; provide a unique anchor",
            Self::TooLarge => "Skill patch exceeds bounded size",
        })
    }
}
pub const MAX_SKILL_BYTES: usize = 2 * 1024 * 1024;
/// UTF-8 exact non-overlapping occurrence semantics, matching Python's exact
/// strategy for LF-text without escape correction. Reject CR and non-exact
/// cases rather than silently choose a similar region.
pub fn replace_unique(body: &str, old: &str, new: &str) -> Result<String, PatchError> {
    if old.trim().is_empty()
        || old == new
        || [body, old, new]
            .iter()
            .any(|s| s.contains('\r') || s.contains('\0'))
    {
        return Err(PatchError::Invalid);
    }
    if body.len() > MAX_SKILL_BYTES || old.len() > MAX_SKILL_BYTES || new.len() > MAX_SKILL_BYTES {
        return Err(PatchError::TooLarge);
    }
    let mut matches = body.match_indices(old);
    let (start, _) = matches.next().ok_or(PatchError::NoMatch)?;
    if matches.next().is_some() {
        return Err(PatchError::Ambiguous);
    }
    let size = body.len() - old.len() + new.len();
    if size > MAX_SKILL_BYTES {
        return Err(PatchError::TooLarge);
    }
    let mut result = String::with_capacity(size);
    result.push_str(&body[..start]);
    result.push_str(new);
    result.push_str(&body[start + old.len()..]);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    #[test]
    fn reviewed_skill_patch_matches_original_exact_strategy() {
        let f: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/reviewed_skill_patch_upstream.json"
        ))
        .unwrap();
        let cases = f["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 884);
        for row in cases {
            let actual = match replace_unique(
                row["body"].as_str().unwrap(),
                row["old"].as_str().unwrap(),
                row["new"].as_str().unwrap(),
            ) {
                Ok(body) => json!({"body":body}),
                Err(PatchError::Invalid) => json!({"error":"invalid"}),
                Err(PatchError::NoMatch) => json!({"error":"no_match"}),
                Err(PatchError::Ambiguous) => json!({"error":"ambiguous"}),
                Err(PatchError::TooLarge) => json!({"error":"too_large"}),
            };
            assert_eq!(actual, row["expected"], "case {row}");
        }
    }
    #[test]
    fn reviewed_skill_patch_refuses_approximation_crlf_and_oversize() {
        assert_eq!(
            replace_unique("one two", "one  two", "new"),
            Err(PatchError::NoMatch)
        );
        assert_eq!(
            replace_unique("one\r\ntwo", "one\ntwo", "new"),
            Err(PatchError::Invalid)
        );
        assert_eq!(
            replace_unique("x", "x", &"a".repeat(MAX_SKILL_BYTES + 1)),
            Err(PatchError::TooLarge)
        );
    }
}
