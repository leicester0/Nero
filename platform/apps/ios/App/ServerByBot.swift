import OrbKit
import SwiftUI

/// Remote server setup is held. This view has no account client, callback,
/// generated command, or request for an install code.
struct ServerByBotSection: View {
    var body: some View {
        PageSection(title: "Server setup unavailable") {
            ProblemLine(text: "Remote setup is disabled in the Nero platform experiment.")
        }
    }

    /// Retain the local eligibility check for whether to show the held notice.
    /// This is metadata only; it does not authorize a bot or an account call.
    static func helper(among bots: [Bot], me: String?) -> Bot? {
        bots.first { $0.archived != true && $0.paused != true && $0.engine != "script" && ($0.owner == nil || $0.owner == me) }
    }
}
