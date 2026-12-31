# Nero

**Public development checkpoint — not production.** See [development scope and asset exclusions](PUBLIC_DEVELOPMENT.md).

Nero is an independent, native Rust agent runtime under reconstruction. It is
not a production-ready release yet. The Rust runtime is being validated
against the official upstream behavior, with explicit functional and security
checks before acceptance.

## Build and test from source

Install Rust with Cargo, then use the repository's locked dependency versions:

```sh
cargo build --locked --release -p nero-cli --bin nero
cargo test --locked --workspace --all-features
```

Use a dedicated `NERO_HOME` when testing and keep your existing agent
configuration separate. Real model, provider, browser, plugin, worker and
platform compatibility must be validated independently; do not infer parity
from the successful build alone. There is no verified published installer or
release yet.

The native HTTP/WebSocket server is local-only: it accepts direct loopback
connections with a canonical local Host and same-origin browser requests.
Non-loopback binds are rejected even with an API key because verified TLS
remote transport is not implemented. Keep the browser on the exact local
server origin; no split public frontend/backend deployment is supported. The
legacy full configuration editor and credential reveal require an explicitly
configured local `NERO_HTTP_API_KEY` in an `Authorization: Bearer` header.
Native redacted settings do not require that key. Legacy reveal is restricted
to recognized provider/tool variables saved in the selected private `.env`,
not process-environment secrets; legacy typed config displays saved layers,
which can differ from loaded runtime until restart.

The desktop/browser chat interface is also being rebuilt. Its native text
mode uses the explicitly selected private profile and configured compatible
provider only; it does not expose general agent tools, plugin execution,
ambient provider fallback, redirects, or automatic retries. If the provider
uses a named `${NAME}` key reference, the actual native listener and desktop
require an exact matching unique entry in the selected owner-private `.env`
file; an ambient-only reference is refused. If a host variable is also present
it must agree. A changed configuration or credential requires explicit reload
(or restart of the listener); never put a real credential in source control.
The provider's optional `streaming.enabled: true` supports bounded server-sent
text events, but only a complete verified response is committed atomically.
This is not live incremental token rendering.

A separate experimental web and desktop UTC utility is default-off. An owner must
explicitly set `native_utc_pilot: true` in the selected private configuration
and restart the actual local listener or explicitly refresh the desktop profile. It is only eligible for a literal
unauthenticated `http://127.0.0.1:<port>/v1` nonstream provider; it does not
accept arbitrary model prompts or tool names. The link or native desktop card appears in an eligible
conversation, and opening it does not make a provider request. Requesting a
proposal sends a fixed UTC question with no conversation history, followed by
an explicit one-use owner approval to read the UTC clock. The captured clock
value is displayed locally, not forwarded or persisted as a conversation.
Deny or cancel explicitly; pending reviews expire. Desktop keeps the owned
review runtime active until the decision/cancellation completes, and blocks
ordinary send/rename while it owns the turn. This is not general native
agent tools, a live provider acceptance result, or a Mac visual acceptance.

The web listener and native desktop also offer a separate experimental reply
pilot. It requires both `native_utc_pilot: true` and
`native_utc_reply_pilot: true` in the selected private configuration, followed
by listener restart or explicit desktop profile refresh. This uses the same
strict local provider eligibility. The first owner decision
captures a timestamp, and a distinct second decision can forward that exact
timestamp and the fixed question to the same local endpoint for one reply.
The endpoint and timestamp are shown before forwarding. The reply is displayed
as escaped literal text with no additional tools or conversation history. Nero
cannot verify whether the configured local endpoint relays requests elsewhere.
The original capture-only workflow remains separate. Desktop keeps the owned
review runtime active through both decisions.

Portable memory import preview validates only explicitly supplied text and
returns entry and budget counts without reading or modifying saved notes.
Actual additions require a separate approval of the existing atomic batch.

Text-only child delegation requires an exact trusted host approval. A
configured monetary cap (or a trusted remaining monetary cap) now refuses
child dispatch because the provider contract cannot reserve an authoritative
upper cost for a child request. Uncapped approved children remain text-only
and sequential. Their provider-reported usage is separate from parent
estimates; missing child usage is unknown, not zero. Neither the parent
estimate nor this child guard is a whole-session billing guarantee. Actual
parallel isolated workers remain subject to the separate engine acceptance.

The retained JS/TS UI and SDK references are separate from the native Rust
runtime.

## License and provenance

MIT; see [LICENSE](LICENSE) and [PROVENANCE.md](PROVENANCE.md). The original
copyright and license notices are retained.
