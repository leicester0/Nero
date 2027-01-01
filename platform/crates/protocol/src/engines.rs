//! The coding agents and model providers a bot can run on, besides Claude.

use crate::secrets::debug_without_secrets;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A model provider the person can give a key for, in `GET /api/providers`. The key itself is never sent back.
#[derive(Serialize, Deserialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    /// What a bot's model starts with: `openrouter` in `openrouter/moonshotai/kimi-k2`.
    pub id: String,
    pub name: String,
    /// Whether a key is set (for `custom`: whether the endpoint is set).
    pub set: bool,
    /// The endpoint of the person's own provider.
    #[serde(default)]
    pub base_url: Option<String>,
}

/// The engines of the other coding agents, by id and name, as the server's catalog lists them (a server test keeps the
/// two equal). A client that knows the ids can tell such a bot's engine from the others without asking the server.
pub const AGENT_ENGINES: [(&str, &str); 6] = [
    ("opencode", "OpenCode"),
    ("gemini", "Gemini CLI"),
    ("kimi", "Kimi Code"),
    ("cursor", "Cursor"),
    ("copilot", "GitHub Copilot"),
    ("antigravity", "Gemini (Antigravity)"),
];

/// The name of one of the other coding agents by its engine's id.
pub fn agent_name(engine: &str) -> Option<&'static str> {
    AGENT_ENGINES.iter().find(|(id, _)| *id == engine).map(|(_, name)| *name)
}

/// One of the other coding agents a server can run (OpenCode, Gemini CLI, …), in `GET /api/agents`. The `id` is the
/// engine's name; its models are at `GET /api/models/{id}`.
#[derive(Serialize, Deserialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    /// Whether the agent is on the server. The server installs OpenCode and Antigravity, the others are installed by hand.
    pub installed: bool,
}

/// `PUT /api/providers/{provider}`.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SetProvider {
    /// The API key; required except for `custom`, where an endpoint may need none.
    #[serde(default)]
    pub key: Option<String>,
    /// Required for `custom`, an `http` or `https` address of an OpenAI-compatible API (`…/v1`).
    #[serde(default)]
    pub base_url: Option<String>,
}

debug_without_secrets!(SetProvider { base_url; key });

// This ID is a proposed, separately selected native engine, not an installed
// ACP executable or an additional entry in AGENT_ENGINES. Nothing in this
// held lexical selector admits a turn, writes a bot, or changes the current
// create/update/runtime/catalog/default code paths.
pub const HELD_NERO_NATIVE_ENGINE: &str = "nero-native";

/// Classify an existing optional bot-engine wire field without normalizing it.
/// Unknown strings keep their original bytes; absent and empty remain distinct.
/// This is not a capability or authority check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldBotEngineSelection<'a>(HeldBotEngineKind<'a>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldBotEngineKind<'a> {
    Missing,
    Empty,
    Existing(&'a str),
    LegacyPi,
    NeroNativeHeld,
    Unknown(&'a str),
}

/// Only a lexical candidate for the unchanged legacy checks; not a dispatch grant.
/// In particular, an existing candidate STILL requires the original owner,
/// installed executable, provider/model/account, and runtime admission checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldBotEngineMutation<'a> {
    UseExistingDefault,
    LeaveUnchanged,
    ExistingCandidate(&'a str),
    RefuseNativeUntilVerified,
    RefuseUnknown,
}

impl<'a> HeldBotEngineSelection<'a> {
    pub fn classify(raw: Option<&'a str>) -> Self {
        use HeldBotEngineKind as K;
        Self(match raw {
            None => K::Missing,
            Some("") => K::Empty,
            Some("pi") => K::LegacyPi,
            Some(HELD_NERO_NATIVE_ENGINE) => K::NeroNativeHeld,
            Some(id @ ("claude" | "codezal" | "codex" | "script")) => K::Existing(id),
            Some(id) if agent_name(id).is_some() => K::Existing(id),
            Some(id) => K::Unknown(id),
        })
    }

    pub fn as_wire(self) -> Option<&'a str> {
        use HeldBotEngineKind as K;
        match self.0 {
            K::Missing => None,
            K::Empty => Some(""),
            K::LegacyPi => Some("pi"),
            K::NeroNativeHeld => Some(HELD_NERO_NATIVE_ENGINE),
            K::Existing(id) | K::Unknown(id) => Some(id),
        }
    }

    /// Mirrors the existing lexical create policy; never chooses a server
    /// default itself, and never turns an explicit native request into default.
    pub fn for_create(self) -> HeldBotEngineMutation<'a> {
        use HeldBotEngineKind as K;
        use HeldBotEngineMutation as M;
        match self.0 {
            K::Missing | K::Empty => M::UseExistingDefault,
            K::Existing(id) => M::ExistingCandidate(id),
            K::LegacyPi => M::ExistingCandidate("codezal"),
            K::NeroNativeHeld => M::RefuseNativeUntilVerified,
            K::Unknown(_) => M::RefuseUnknown,
        }
    }

    /// PATCH differs: absent means unchanged and the empty engine is refused.
    pub fn for_update(self) -> HeldBotEngineMutation<'a> {
        match self.0 {
            HeldBotEngineKind::Missing => HeldBotEngineMutation::LeaveUnchanged,
            HeldBotEngineKind::Empty => HeldBotEngineMutation::RefuseUnknown,
            _ => self.for_create(),
        }
    }

    /// A name which the original runner recognizes, not a runnable lease.
    /// Missing/empty and the mutation-only alias cannot mean "run default".
    /// The only native result is explicit refusal; no external CLI candidate.
    pub fn for_dispatch(self) -> HeldBotEngineMutation<'a> {
        use HeldBotEngineKind as K;
        use HeldBotEngineMutation as M;
        match self.0 {
            K::Existing(id) => M::ExistingCandidate(id),
            K::NeroNativeHeld => M::RefuseNativeUntilVerified,
            _ => M::RefuseUnknown,
        }
    }
}

#[cfg(test)]
mod held_native_engine_selection_tests {
    use super::*;
    use crate::{CreateBot, UpdateBot};
    use serde_json::json;

    #[test]
    fn absent_empty_and_legacy_alias_keep_the_existing_mutation_meanings() {
        use HeldBotEngineMutation as M;
        use HeldBotEngineSelection as S;
        assert_eq!(S::classify(None), S(HeldBotEngineKind::Missing));
        assert_eq!(S::classify(Some("")), S(HeldBotEngineKind::Empty));
        assert_eq!(S(HeldBotEngineKind::Missing).as_wire(), None);
        assert_eq!(S(HeldBotEngineKind::Empty).as_wire(), Some(""));
        assert_eq!(
            S(HeldBotEngineKind::Missing).for_create(),
            M::UseExistingDefault
        );
        assert_eq!(
            S(HeldBotEngineKind::Empty).for_create(),
            M::UseExistingDefault
        );
        assert_eq!(
            S(HeldBotEngineKind::Missing).for_update(),
            M::LeaveUnchanged
        );
        assert_eq!(S(HeldBotEngineKind::Empty).for_update(), M::RefuseUnknown);
        let pi = S::classify(Some("pi"));
        assert_eq!(pi.as_wire(), Some("pi"));
        assert_eq!(pi.for_create(), M::ExistingCandidate("codezal"));
        assert_eq!(pi.for_update(), M::ExistingCandidate("codezal"));
        for raw in [None, Some(""), Some("pi")] {
            assert_eq!(S::classify(raw).for_dispatch(), M::RefuseUnknown);
        }
    }

    #[test]
    fn all_original_engines_are_unchanged_and_native_is_not_an_external_cli() {
        use HeldBotEngineMutation as M;
        use HeldBotEngineSelection as S;
        assert_eq!(
            AGENT_ENGINES.map(|(id, _)| id),
            [
                "opencode",
                "gemini",
                "kimi",
                "cursor",
                "copilot",
                "antigravity"
            ]
        );
        assert_eq!(agent_name(HELD_NERO_NATIVE_ENGINE), None);
        for id in ["claude", "codezal", "codex", "script"]
            .into_iter()
            .chain(AGENT_ENGINES.map(|(id, _)| id))
        {
            let got = S::classify(Some(id));
            assert_eq!(got, S(HeldBotEngineKind::Existing(id)));
            assert_eq!(got.as_wire(), Some(id));
            assert_eq!(got.for_create(), M::ExistingCandidate(id));
            assert_eq!(got.for_update(), M::ExistingCandidate(id));
            assert_eq!(got.for_dispatch(), M::ExistingCandidate(id));
        }
    }

    #[test]
    fn explicit_native_or_unknown_requests_never_fall_back_to_a_legacy_engine() {
        use HeldBotEngineMutation as M;
        use HeldBotEngineSelection as S;
        let native = S::classify(Some(HELD_NERO_NATIVE_ENGINE));
        assert_eq!(native, S(HeldBotEngineKind::NeroNativeHeld));
        assert_eq!(native.as_wire(), Some(HELD_NERO_NATIVE_ENGINE));
        assert_eq!(native.for_create(), M::RefuseNativeUntilVerified);
        assert_eq!(native.for_update(), M::RefuseNativeUntilVerified);
        assert_eq!(native.for_dispatch(), M::RefuseNativeUntilVerified);
        for raw in [
            "Nero",
            "nero",
            "NERO-NATIVE",
            "nero-native ",
            " nero-native",
            "unknown",
        ] {
            let got = S::classify(Some(raw));
            assert_eq!(got, S(HeldBotEngineKind::Unknown(raw)));
            assert_eq!(got.as_wire(), Some(raw));
            assert_eq!(got.for_create(), M::RefuseUnknown);
            assert_eq!(got.for_update(), M::RefuseUnknown);
            assert_eq!(got.for_dispatch(), M::RefuseUnknown);
        }
    }

    #[test]
    fn actual_create_update_wire_roundtrips_without_new_fields_or_implicit_selection() {
        use HeldBotEngineSelection as S;
        for raw in [
            None,
            Some(""),
            Some("pi"),
            Some("claude"),
            Some("opencode"),
            Some(HELD_NERO_NATIVE_ENGINE),
            Some("future-engine"),
        ] {
            let mut create = json!({"name": "Fixture"});
            let mut update = json!({});
            if let Some(id) = raw {
                create["engine"] = json!(id);
                update["engine"] = json!(id);
            }
            let c: CreateBot = serde_json::from_value(create).unwrap();
            let u: UpdateBot = serde_json::from_value(update).unwrap();
            assert_eq!(c.engine.as_deref(), raw);
            assert_eq!(u.engine.as_deref(), raw);
            assert_eq!(S::classify(c.engine.as_deref()).as_wire(), raw);
            assert_eq!(S::classify(u.engine.as_deref()).as_wire(), raw);
            let c2: CreateBot = serde_json::from_value(serde_json::to_value(&c).unwrap()).unwrap();
            let u2: UpdateBot = serde_json::from_value(serde_json::to_value(&u).unwrap()).unwrap();
            assert_eq!(c2, c);
            assert_eq!(u2, u);
        }
        let null: CreateBot =
            serde_json::from_value(json!({"name": "Fixture", "engine": null})).unwrap();
        assert_eq!(
            S::classify(null.engine.as_deref()),
            S(HeldBotEngineKind::Missing)
        );
    }
}
