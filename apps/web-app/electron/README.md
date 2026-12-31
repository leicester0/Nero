# Nero Electron reference client

Development only. This legacy reference is not the primary native Rust
desktop client and has not completed platform acceptance.

## Local source build

```sh
cd apps/web-app
pnpm install
pnpm dev:web
pnpm dev:desktop
```

Local packaging commands are `pnpm dist:desktop`, `pnpm dist:mac`,
`pnpm dist:win`, and `pnpm dist:linux`. They pass `--publish never`.
No release service or automatic update channel is configured in this export.
A separate verified installer, signing and release process is required.
