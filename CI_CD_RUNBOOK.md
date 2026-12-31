# Nero development checks

No CI publishing, release or production deployment workflows are configured
in this source checkpoint. Run local checks with an isolated development
profile and synthetic test credentials only. The Rust source build and
locked workspace tests are described in the top-level README.

Historical JS/TS/Electron/mobile clients are unverified references. They
must not be distributed or declared production-ready merely because an
individual workspace build succeeds.
