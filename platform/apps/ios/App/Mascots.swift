import UIKit

/// No upstream stock artwork is bundled or offered. Legacy stored avatar
/// identifiers are metadata only, not a selectable avatar integration.
let mascots: [(id: String, color: String)] = []

func mascot(_ id: String) -> (id: String, color: String)? { nil }

@MainActor func mascotPicture(_ id: String) -> UIImage? { nil }

func isLegacyMascot(_ id: String) -> Bool { id.hasPrefix("mascot-") }
