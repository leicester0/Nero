# Public development checkpoint — not a production release

Reviewed internal source reference: `b907dc6aed6a2b32bc062f0dd8208b98e05bfe6f`.
This public export contains the native Rust runtime and selected legacy
references, without the source repository history, credentials, profiles,
private project data, or test logs. It is a new source snapshot, not a
recovery of the previously lost work.

## Scope and asset changes

- Original MIT copyright/permission notices and provenance remain.
- The inherited Collapse, Rules, Mondwest and NeueBit web fonts are
  omitted because public redistribution rights have not been established.
  System fonts supply the fallback styling.
- The inherited dashboard backdrop and icon artwork are omitted; an original
  simple geometric N mark and CSS-only background replace those assets.
  The SVG and corresponding raster icon depict the same original basic
  geometry and use no bundled font or copied artwork.
- Legacy Vercel configuration, unchecked installer/formula generation,
  live-cloud mutating smoke, automatic Electron update path and publish
  configuration are absent or disabled. Local packaging is publish-never.
- Genuine third-party provider and protocol identifiers remain where needed.
  Retired-provider host literals are deny predicates and test fixtures,
  not configured hosted inference defaults. No separate provider credentials
  or OAuth client ownership are implied by redistributing the source.

## Verification

This is a development candidate, not a signed release or production-ready
system. No claims of full upstream compatibility, real model/browser/worker
acceptance or mobile/desktop platform security are made. Release and
deployment require independent verification and explicit authorization.
