# Provenance and licenses

Nero's Rust baseline is a fork and adaptation of
[Lumio Research's Hermes Agent RS](https://github.com/Lumio-Research/hermes-agent-rs),
commit `9a145877cacfde43efa07115536b71c51344de75`, released under MIT.
The original copyright notice and permission text are retained in LICENSE.

The behavioral reference is the original
[Nous Research Hermes Agent](https://github.com/NousResearch/hermes-agent),
pinned to `fc21b1988dfb20325014cc473c25430d595da5c1`. The name is recorded
here to provide attribution, not to imply endorsement or affiliation.
Nero's feature parity with that reference remains under active verification.

Genuine third-party dependency and protocol identifiers are retained where
renaming would break interoperability, including the React Native/Babel
Hermes parser packages, model identifiers (where supported) and external
benchmark dataset identifiers. No retired provider is implied by those
references.

The public development export omits inherited third-party font binaries and
unverified artwork, and supplies an original geometric Nero icon and
system-font fallbacks. No additional commercial font rights are granted.
See [PUBLIC_DEVELOPMENT.md](PUBLIC_DEVELOPMENT.md).
