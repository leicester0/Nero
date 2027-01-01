#![allow(clippy::ptr_arg)]
//! Nero Skills Crate
//!
//! Implements the skills system (Requirement 12) for Nero Agent.
//! Provides skill management, local file storage, hub client, security
//! validation, and versioning.

mod guard;
mod patch;
mod support_path;
mod compatibility;
mod skill_lint;
mod description_patch;
pub mod learning_graph;
mod text_import;
mod roster;
mod hub;
mod skill;
mod store;
mod version;

pub use guard::SkillGuard;
pub use roster::{PortableSkillRoster,selected_skill_metadata_current};
#[cfg(unix)]
pub use roster::ProfileSkillIndex;
pub use hub::{SkillUpdate, SkillsHubClient};
pub use skill::{SkillError, SkillManager};
pub use store::{FileSkillStore, SkillStore, ReviewedPromptSkill, MAX_REVIEWED_PROMPT_SKILL_BYTES};
pub use store::{PortableSkillPatchTarget,ReviewedPortableSkillPatch,PortableSkillPatchOutcome,PortableSkillPatchReceipt};
pub use store::{ReviewedPortableSkillCreate,PortableSkillCreateOutcome,PortableSkillCreateReceipt,PortableSkillCreateTarget};
pub use version::{compare_versions, compute_version, track_change, SkillChange, SkillVersion};
