//! Held experimental browser integration. The original release artifact,
//! digest, signature, executable and bundle names belong to upstream and
//! cannot be renamed into a verified Nero download. No account link, cache
//! check, runtime manager, download, or pre-installed engine is used here.
use crate::App;

const HELD: &str = "Browser engine unavailable in the Nero platform experiment: no reviewed engine has been configured.";

fn held() -> anyhow::Result<bool> {
    Err(anyhow::anyhow!(HELD))
}

/// A link cannot lend a previous or downloaded engine during the hold.
pub(crate) async fn lend_installed(_app: &App) {}

/// Refuse before any download, and propagate the error to the caller instead
/// of treating it as permission to fall back to a server browser.
pub(crate) async fn lend(_app: &App) -> anyhow::Result<bool> {
    held()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_engine_refuses_with_fixed_message() {
        assert_eq!(held().unwrap_err().to_string(), HELD);
    }
}
