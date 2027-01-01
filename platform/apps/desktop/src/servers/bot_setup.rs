//! Remote server setup is intentionally held in the experiment. No install
//! code is requested or displayed, no chat task is drafted, and no command is
//! generated from an account or a stale event.

use crate::text::t;
use crate::Host;

impl Host {
    /// Retained only to safely discard any old completion event. Never echo
    /// a returned install code/error or forward it to a bot.
    pub(crate) fn server_bot_setup_event(&mut self, _bot: String, _code: Result<String, String>) {
        self.settings.server_busy = false;
        self.said = Some(t!("servers_bot_setup_held_hint").into());
    }
}
