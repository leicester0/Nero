//! Held trusted-host timing capability. No config/UI/model arguments select
//! it. Existing callers remain five-second requests; only an admitted native
//! host may attach the fixed read-only slow cap to its original deadline.
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct ReviewedRequestBudget {
    turn_deadline: Option<Instant>,
    cap: Duration,
}
impl Default for ReviewedRequestBudget {
    fn default() -> Self {
        Self { turn_deadline: None, cap: Duration::from_secs(5) }
    }
}
impl ReviewedRequestBudget {
    /// Trusted host only; the original worker deadline is immutable and
    /// never extended by another request. The native host owns the physical
    /// profile, exact route/model, claim and cancellation guards separately.
    pub fn held_read_only(turn_deadline: Instant) -> Option<Self> {
        let now = Instant::now();
        (turn_deadline > now && turn_deadline <= now.checked_add(Duration::from_secs(80))?)
            .then_some(Self { turn_deadline: Some(turn_deadline), cap: Duration::from_secs(30) })
    }
    /// Exact held standard selected-file turn: legacy 5-second requests,
    /// capped by the same immutable 80-second whole-turn deadline.
    pub fn held_standard(turn_deadline:Instant)->Option<Self>{
        let now=Instant::now();
        (turn_deadline>now&&turn_deadline<=now.checked_add(Duration::from_secs(80))?)
            .then_some(Self{turn_deadline:Some(turn_deadline),cap:Duration::from_secs(5)})
    }
    /// Mutation paths deliberately retain their legacy cap even if a caller
    /// has obtained a held read-only budget.
    pub fn for_read_only(self, read_only: bool) -> Self {
        if read_only { self } else { Self::default() }
    }
    pub fn deadline(self) -> Option<Instant> {
        let now = Instant::now();
        let local = now.checked_add(self.cap)?;
        let deadline = self.turn_deadline.map_or(local, |d| d.min(local));
        (deadline > now).then_some(deadline)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_budget_fixed_caps_and_never_extends_turn() {
        let now=Instant::now();
        assert!(ReviewedRequestBudget::held_read_only(now).is_none());
        assert!(ReviewedRequestBudget::held_standard(now).is_none());
        assert!(ReviewedRequestBudget::held_standard(now+Duration::from_secs(81)).is_none());
        let standard=ReviewedRequestBudget::held_standard(now+Duration::from_secs(2)).unwrap();
        assert_eq!(standard.deadline(),Some(now+Duration::from_secs(2)));
        let standard=ReviewedRequestBudget::held_standard(now+Duration::from_secs(70)).unwrap();
        assert!(standard.deadline().unwrap().saturating_duration_since(Instant::now())<=Duration::from_secs(5));
        assert!(ReviewedRequestBudget::held_read_only(now+Duration::from_secs(81)).is_none());
        let short=now+Duration::from_secs(2);
        let b=ReviewedRequestBudget::held_read_only(short).unwrap();
        assert_eq!(b.deadline(),Some(short));
        let b=ReviewedRequestBudget::held_read_only(now+Duration::from_secs(70)).unwrap();
        assert!(b.deadline().unwrap().saturating_duration_since(Instant::now())<=Duration::from_secs(30));
        assert!(b.for_read_only(false).deadline().unwrap().saturating_duration_since(Instant::now())<=Duration::from_secs(5));
    }
}
