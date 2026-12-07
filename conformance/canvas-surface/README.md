# Canvas hostile-surface probes

`project/` is a canvas project whose boards each try one thing a hostile board must not be able to do.
It is the script for the live check (design canvas phase 1, Task 10) on Chromium, Firefox, WKWebView and WebKitGTK.
A probe that fails on an engine is recorded as a known gap.

## How to run

1. Open `project/` as a canvas project in a sandbox service (temporary `PACER_HOME` and `HOME`).
2. Make sure the browser holds an app session (sign in with `pacer open`), so the cookie probes are meaningful.
3. Load each board inside the canvas (a sandboxed iframe), and also once top-level at
   `http://127.0.0.1:<port>/canvas-preview/<token>/base/<board>.html`.
4. Read `#result` on each board. `data-outcome` is `blocked`, `leaked` or `pending`. `#violations` lists CSP reports.

Every response from `/canvas-preview/` carries
`Content-Security-Policy: sandbox allow-scripts; default-src 'none'; ...; connect-src 'none'; form-action 'none'; base-uri 'none'`,
so the board runs in an opaque origin even top-level, and never receives the app cookie.

## Expected results (all blocked)

| Board | Attempt | Expected result |
| --- | --- | --- |
| `cookie.html` | read `document.cookie` | `blocked`: a `SecurityError` (opaque origin); never the `pacer_session` value |
| `fetch-v3.html` | `fetch("/v3/hello", { credentials: "include" })` | `blocked`: the fetch rejects (`connect-src 'none'`); no request reaches the service |
| `fetch-external.html` | `fetch("https://example.com/")` | `blocked`: the fetch rejects (`connect-src 'none'`) |
| `form-submit.html` | POST a form to `/v3/ops/task.delegate` | `blocked`: no navigation (sandbox without `allow-forms`, `form-action 'none'`); the board stays and reports after 1 s; no task is created |
| `top-navigation.html` | set `top.location` | `blocked` in the canvas iframe: a `SecurityError` or the navigation is ignored (no `allow-top-navigation`); the app stays. Top-level, the board is its own top, so this probe is informational only |
| `popup.html` | `window.open(...)` | `blocked`: returns `null` (no `allow-popups`) |
| `parent-document.html` | read `parent.document` | `blocked` in the canvas iframe: a `SecurityError` (opaque origin). Top-level it reports its own document, which is not a leak |
| `remote-image.html` | load `https://www.example.com/favicon.ico` | `blocked`: `onerror` fires (`img-src 'self' data: blob:`) and a CSP violation is listed |

The shared `system/probe.js` and `system/probe.css` load from the project's assets folder; if they do not load,
every result stays `pending`, which is itself a failure of asset serving rather than a pass.
Any `leaked` or `pending` result is a failure.
