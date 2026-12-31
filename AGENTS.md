# Nero development

- Keep native runtime implementation in Rust. Reference-only fixture tools
  must never be required for normal runtime execution.
- Preserve the locked dependency set and required third-party licenses.
- Use a separate NERO_HOME and temporary workspaces for tests.
- Never assume a provider or tool is configured; do not use real credentials
  or external services in default test runs.
- New behavior requires focused regression evidence, followed by full
  workspace verification. Do not claim feature parity or production readiness
  without acceptance evidence.
