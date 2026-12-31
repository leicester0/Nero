# Nero Agent — Admin Dashboard

Browser-based admin dashboard for operators and maintainers. It is used for platform management (status, logs, sessions, config, analytics, cron, skills, keys).

Cloud Agent end-user chat/create flows are intentionally hosted in `apps/web-app`, not in this dashboard.

## Stack

- **Vite** + **React 19** + **TypeScript**
- **Tailwind CSS v4** with custom dark theme
- **shadcn/ui**-style components (hand-rolled, no CLI dependency)

## Development

```bash
# Rust binary: start the API server (default http://127.0.0.1:8787; see vite.config.ts)
cd ../
nero serve --no-gateway --no-cron --port 8787

# In another terminal, start the Vite dev server (with HMR + API proxy)
cd apps/dashboard/
npm run dev
```

The Vite dev server proxies `/api` to `NERO_SERVER_URL` or `http://127.0.0.1:8787` by default.

This retained dashboard is a development reference. The native Rust plain
HTTP listener is loopback-only, even when an API key is configured. Bound
requests require a direct loopback peer, canonical local Host and same-origin
browser traffic; forwarding and cross-origin WebSocket upgrades are rejected.
Remote listeners remain unavailable pending verified TLS and authentication.
Legacy raw configuration/credential reveal requires an explicitly configured
local bearer header (never a URL query); native redacted settings remain
available on the local owner interface. No automated hosting configuration
is included.

## Build

```bash
npm run build
```

Output directory is **`apps/dashboard/dist`** (Vite `outDir`). For Rust **same-origin** installs, the `nero serve` may still serve that folder when `NERO_SERVE_WEB_STATIC` is not disabled and the path exists.

## Structure

```
src/
├── components/ui/   # Reusable UI primitives (Card, Badge, Button, Input, etc.)
├── lib/
│   ├── api.ts       # API client — typed fetch wrappers for all backend endpoints
│   └── utils.ts     # cn() helper for Tailwind class merging
├── pages/
│   ├── StatusPage   # Agent status, active/recent sessions
│   ├── ConfigPage   # Dynamic config editor (reads schema from backend)
│   └── EnvPage      # API key management with save/clear
├── App.tsx          # Main layout and navigation
├── main.tsx         # React entry point
└── index.css        # Tailwind imports and theme variables
```
