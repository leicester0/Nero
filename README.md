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

The desktop/browser chat interface is also being rebuilt. The retained JS/TS
UI and SDK references are separate from the native Rust runtime.

## License and provenance

MIT; see [LICENSE](LICENSE) and [PROVENANCE.md](PROVENANCE.md). The original
copyright and license notices are retained.
