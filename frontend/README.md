# Cortex Console (frontend)

The Cortex Console: a Svelte 5 + TypeScript single-page app built with Vite,
served by the daemon at `/ui/`. It replaced the vanilla-JS console on
2026-10-02; bookmarks into the old one (`#/console`, `#/atlas`,
`#/coordination`) land on the matching view.

## Develop

Requires Node 22.12 or newer.

```bash
# terminal 1: a disposable daemon listening on 127.0.0.1:8770 (see
# rust/daemon/README.md "Running it"; never your live bank)

# terminal 2
cd frontend
npm ci
npm run dev          # http://localhost:5173/ui/
```

The dev server proxies `/api` and `/health` to `http://127.0.0.1:8770`. The
Board needs that daemon's bearer token (kept in browser storage as
`pl_token`, see Notes).

## Check, test and build

`npm test` requires Google Chrome (stable), included on the Ubuntu CI runner.
After `npm ci`, run `npm test -- passkey-journeys` to run just the rendered
scenario. Playwright opens headless Chrome with a temporary profile. The
test serves the same page as the manual check on a local, ephemeral port
with synthetic responses and no daemon proxy.

```bash
npm run check        # svelte-check, warnings fail
npm test             # vitest: src/**/*.test.ts and scripts/**/*.test.mjs
npm run build        # writes dist/
```

`npm run build` empties `frontend/dist/` and writes the build
there, then runs `scripts/check-dist.mjs`, which fails if the output contains
an absolute local path or this machine's user or host name. A generic account
name such as `dev` or `runner` identifies no one and is skipped, with one line
saying so (`scripts/local-ids.mjs`).

**The build output is committed.** The daemon image ships these files
without building them (`ops/Dockerfile.daemon-rust` copies `frontend/dist`).
Commit the output of `npm run build` with any source change.
CI's `frontend` job runs the check, the tests and the
build, and fails if the rebuilt output differs from what is committed.
`.gitattributes` checks the sources out with LF line endings on every OS so
that a Windows build and the Linux CI build produce the same bytes.

## Layout

- `src/views/`: one component per route; `src/lib/nav.ts` lists the routes.
- `src/lib/api/client.ts`: `get`, `post` and `softError` (several write
  routes answer HTTP 200 with `{"error": ...}`; a view must check before it
  reports success).
- `src/lib/overlay.svelte.ts`: `toast()` and `confirm()`;
  `src/lib/reviewActions.ts` and `reviewRunner.svelte.ts`: every graph
  review decision, shared by the Graph and Review views.
- `src/lib/dreamer.ts`: the Settings view's dreamer model list, kept in step
  with the installers and shims by `tests/test_extractor_model_lists.py`.
- `public/vendor/`: the vendored 3D engine (see its README for provenance
  and the licence audit), copied into the build unchanged.

## Notes

- Browser storage keys: `pl_token` (bearer token) and `pl_theme` (`dark` or
  `light`), the keys the console has always used.
- No runtime requests to third-party hosts: Geist and Geist Mono (variable
  woff2 from the `geist` npm package, version 1.7.2) are vendored under
  `src/fonts/` with their SIL Open Font License (`src/fonts/LICENSE.txt`).
  The package itself is not a dependency: it declares Next.js as a peer, which
  `npm ci` would install for nothing. To update the fonts, copy the two files
  from a newer release and note the version here.
- Text from the bank is rendered as text: no `{@html}` anywhere, and a URL
  written by an agent is linked only when it is plain http(s)
  (`src/lib/safe.ts`). The 3D galaxy's tooltips are DOM nodes for the same
  reason (`tests/test_console_source_guards.py`).
- The Board reads `GET /api/agents?view=coordination`. A maintainer signed
  in with a passkey can also read a role's thread with them and send or
  withdraw passkey-signed messages there (`/api/maintainer`).
