# Explicit named profile CLI selection (bounded native subset)

The original CLI resolves `--profile` / `-p` before its command parser:
`hermes_cli/main.py::_apply_profile_override` and
`hermes_cli/profiles.py::get_profile_dir` in pinned upstream
`fc21b1988dfb20325014cc473c25430d595da5c1`. It sets the process home and
uses the root for `default` or `profiles/<validated-name>` for another
profile. This native slice preserves the explicit existing-profile selection
without changing ambient environment or activating previously unscoped
legacy handlers.

```sh
nero --profile alpha config get model
nero --profile beta model
nero --profile alpha sessions list
nero --profile default profile current
```

The name must be lowercase ASCII, start with a letter or digit, and contain
only lowercase letters, digits, hyphens and underscores (1–64 chars).
The default base is the OS account home plus `.nero`, not a caller's
`HOME` / `NERO_HOME` override, current directory, sticky profile or
ambient provider settings. When **explicitly combined** with the existing
`--config-dir /absolute/base` (or `-C`), that path is the base directory
and the named profile is selected *within* it, never an escape or arbitrary
caller-supplied profile pathname. The base, existing `profiles` parent
and selected profile must be canonical owner-private 0700 directories
on the same filesystem; symlink/alias/unsafe modes, wrong owner or changed
identities are refused. No directory is auto-created, chmod'd or migrated.
Legacy `profiles/<name>.yaml` stub aliases are not profile directories.

## Supported scoped operations

- `config get model`, `config get personality`, `config get max_turns`: only
  the fixed scalar from the exact existing private 0600 `config.yaml`.
  Model/personality identifiers are bounded, syntax- and recognized-secret
  screened; unsupported keys and unsafe values are refused without echo.
  No raw config, URLs, system prompts, credentials, overlay, ambient env or
  fallback defaults displayed. Unset scalar is reported as not set.
- `model` (no arguments) shows the same selected scalar, without provider
  discovery or dispatch.
- `profile current` (or `profile` with no action) reports only the selected
  name, no sticky-default mutation.
- `sessions list` (or no action) returns bounded validated IDs of only CLI
  platform rows from the selected existing private `sessions.db`, never
  titles, messages or other platform rows. Existing SQLite read-only and
  nofollow session opening is reused; strict 0600 ownership and rollback
  journal format, no existing WAL/SHM/journal, exact pre/post identity are
  required. Missing/unsafe/busy/legacy session storage is refused, not
  mistaken for a default or newly created database. Legacy JSON-only and
  cross-platform session listing are not part of this slice.

All other selected actions, including raw config show/get secrets,
configuration writes, profile creation/switch, session modifications,
chat/model/provider/auth calls and external actions, fail before telemetry
or any legacy/default-profile handler. There is no model call, and no
provider, credential or session initialization. Cooperative owner identity
checks do not promise resistance to hostile same-UID modification at every
syscall; observed change or unsupported storage fails closed.

**Short flag compatibility:** the current Nero parser uses `-p` for
personality. That historical alias remains unchanged for this release;
`--personality` remains supported. Original `-p <profile>` is therefore a
tracked compatibility difference, not silently repurposed. Use
`--profile <name>` for explicit named selection until a separately reviewed
CLI migration resolves the collision. Existing no-`--profile` behavior
is unchanged; the new selected route never falls through to it.

Native parse and actual executable synthetic two-profile/default selection,
invalid/missing, permission/symlink, secret refusal, unsupported actions and
unchanged config/database regression:
`crates/nero-cli/tests/e2e_named_profile.rs`. Full original CLI profile
creation/management, sticky selection, mutating actions, isolated live
AgentLoop/provider routing, session resume and cross-platform Mac acceptance
remain follow-ups.
