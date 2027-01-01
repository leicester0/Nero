//! Temporary source-only platform quarantine. This is intentionally not an
//! authorization system, container boundary, or a real platform runtime.
//! A future reviewed path must use a separately implemented owner-scoped
//! inert constructor/router and typed runtime authority, not change this
//! function to unconditional success. No environment, feature, bot engine,
//! client setting, or caller-supplied token can override the hold.

pub const HELD_REASON: &str = "Experimental platform runtime is held pending safety acceptance.";

pub fn require_runtime_admission() -> anyhow::Result<()> {
    anyhow::bail!(HELD_REASON)
}

#[cfg(test)]
mod tests {
    #[test]
    fn runtime_hold_is_not_a_runtime_setting() {
        let result = super::require_runtime_admission();
        assert_eq!(result.err().map(|e| e.to_string()).as_deref(), Some(super::HELD_REASON));
    }
}
