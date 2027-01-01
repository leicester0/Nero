//! Upstream stock mascot art is excluded from the Nero experiment.
//! Legacy object IDs remain recognizable so stored metadata is not silently
//! rewritten, but have no image, color, selectable entry, or animated face.
//! A genuine separately attributed avatar integration is not available yet.

use rune::Pixels;

/// No stock figures may be selected or used as a default.
pub fn ids() -> impl Iterator<Item = &'static str> {
    std::iter::empty()
}

/// Distinguish unavailable legacy identifiers from other stored avatar data.
/// This does NOT mean a picture exists or can be selected.
pub fn is_one(id: &str) -> bool {
    id.starts_with("mascot-")
}

pub fn color(_id: &str) -> Option<&'static str> {
    None
}

pub fn picture(_id: &str) -> Option<Pixels> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_stock_ids_have_no_art_selection_or_color() {
        assert_eq!(ids().count(), 0);
        for id in ["mascot-mint", "mascot-forest", "mascot-yellow", "mascot-unknown"] {
            assert!(is_one(id));
            assert!(color(id).is_none());
            assert!(picture(id).is_none());
        }
        assert!(!is_one("circle"));
    }
}
