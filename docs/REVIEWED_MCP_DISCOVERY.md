# Reviewed local MCP discovery (backend pilot)

This is an unconnected native backend, not a user-facing integration or a
replacement for existing MCP settings. It performs a real HTTP initialize,
initialized notification, and tools/list using the existing native McpClient
initialization and tool-schema deserialization. Its private transport is
restricted to this three-message sequence. It deliberately returns no live
client, MCP tool registry entries, or tool invocation authority.

## Upstream trace and scope

Pinned original source commit `fc21b1988dfb20325014cc473c25430d595da5c1`,
`tools/mcp/connection.py`:
- `_negotiate_session`, `_serve_session`, `_run_http` implement the original
  session handshake and transport lifecycle.
- `_discover_tools` checks the advertised tools capability before listing.
- `_list_all_tools` calls `_paginate_full_list` with per-page timeout; discovery
  then registers discovered tools and records trust metadata.

The existing native legacy client/manager already implements discovery and
invocation, but the legacy SSE transport relies on a general HTTP client,
uses GET for fallback/discovery, accepts peer-supplied endpoint URLs and reads
whole responses. This slice does not reuse those broad transport capabilities
or change legacy behavior. It reuses the actual client's initialization and
tools/list logic with a crate-private injected transport and empty advertised
client capabilities.

## Trust and connection boundaries

A future trusted owner/profile host must own its own in-memory
`ReviewedRegistry`. Registration only accepts the exact canonical literal
`http://127.0.0.1:<nonzero decimal port>/mcp` (IPv4 loopback, no DNS, arbitrary
paths, query, credentials or other hosts), up to 16 named registrations.
Registration alone is not permission to connect.

1. Prepare a proposal, display the exact name and endpoint to the owner, and
   await direct affirmative review for this exact action. Preparation and
   confirmation do not connect. A denial drops the proposal.
2. Only trusted host code calls confirm_owner_review (the API **does not
   authenticate the owner**; no transport/serialization/authenticated host
   route is wired here). A nonclone, nonserialized exact-entry grant expires
   at the original two-minute proposal deadline. Replacing/removing even the
   same endpoint invalidates the proposal/grant. A different registry cannot
   use it.
3. Consume the grant in discover; no retry on refusal or timeout. The
   immutable registry borrow pins the selection during the bounded operation.
   The operation ends within five seconds or the remaining review deadline.
4. Return only typed top-level schema field metadata (name, simple type and
   required flag; up to 64 tools and 32 fields per tool). This is **not** full
   JSON Schema validation or a safe tool execution commitment. Descriptions,
   defaults, raw instructions and arbitrary nested schema values are not
   returned. Identifiers with recognizable credential-token shapes (even embedded within longer identifiers) are refused. This is not a general secret classifier. Names remain untrusted peer-supplied metadata for owner viewing;
   do not treat them as tool instructions or send them to a model automatically.

The HTTP client explicitly disables proxy discovery, redirects and retries.
Only POST to the approved endpoint is allowed. It sends no authentication,
cookies, ambient credentials or other user headers. It requires matching
JSON-RPC version/response IDs, recursive duplicate-key rejection, protocol version 2024-11-05, an advertised
tools capability, empty 202 initialized acknowledgement, and bounded JSON
responses (64KiB each, including streamed HTTP bodies). It refuses
sessionful/SSE endpoints and pagination rather than presenting an incomplete
catalog as complete. Errors are fixed and do not echo arbitrary peer content.
Loopback constrains the destination address, **not the identity of a peer
process**; no authentication or protection against a hostile same-UID process
is claimed.

No real network outside the synthetic loopback fixture, remote tool invocation,
stdio process, OAuth, provider access, installed user configuration, credentials,
browser route or desktop UI was used.

## Acceptance

Run `cargo test -p nero-mcp reviewed_discovery --locked --offline` on a
computer permitting disposable loopback TCP fixtures. These are real async
TCP HTTP tests, not mock method calls: verify exact three-request sequence,
typed summary without description/defaults, denied/stale/expired/wrong registry
scope, invalid URLs, redirect suppression, wrong response IDs, wrong protocol,
missing capability, session header rejection, body limits both declared and
chunked, unsupported pagination/typed fields/duplicate names, embedded credential-shaped names, escaped duplicate JSON keys and hanging peer
timeout/connection release. Test requests reject authorization or cookie
headers. The focused suite was independently compiled from the actual crate
source with fingerprint-matched Rust dependencies and run with clean synthetic
environment plus a poisoned localhost proxy and fake model credential. Root
will rerun the Cargo gate from its exact integrated source.

Remaining original parity: persistent owner-authenticated configuration,
trusted provider/host identity, OAuth/headers and consent lifecycle, remote
network policy, full SSE/Streamable HTTP session/pagination, stdio process
isolation, live server work, catalog refresh/namespacing/trust metadata, tool
invocation/approval, resources/prompts, elicitation/sampling, reconnection,
plugin and user-specific integration. This backend does not enable any of
them automatically.
