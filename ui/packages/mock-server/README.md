# CleverCoffee mock server

Fake device API for UI development without hardware. The firmware's routes are in [docs/api.md](../../../docs/api.md).

```sh
cd ui
pnpm install
pnpm dev        # mock server and UI together
pnpm dev:api    # mock server only
```

It listens on `http://localhost:3001` (fixed), keeps state in memory and ignores authentication.

Differences from the device:

- Not every route or response field exists, and parameter validation is looser.
- `/api/ota/filesystem` and `/api/ota/url` simulate updates; the device answers `410 Gone`.
- `/api/dev/*` routes set the backflush shot counter for UI tests.
- The OTA simulation fails 5 % of the time; see `OTA_CONFIG` in `server.ts`.
