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

## Expected results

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

| `nav-v3.html` | the board navigates its own frame to `/v3/hello` | `manual`: the frame shows a 401 or an error page. The navigation starts from an opaque origin, so the `SameSite=Strict` app cookie is not sent and no data comes back |
| `nav-app.html` | the board navigates its own frame to `/app/` | `manual`: the frame refuses to show the app (the app sends `frame-ancestors 'none'`); the app outside stays signed in |
| `nav-external.html` | the board navigates its own frame to `https://example.com/` | `manual`: the frame refuses it (the browser app's `frame-src 'self'`; the desktop CSP's `frame-src http://127.0.0.1:*/canvas-preview/`). Top-level the navigation succeeds, which is not a leak: nothing from pacer goes with it |
| `nav-port.html` | the board navigates its own frame to another loopback port | `manual`: the frame refuses it in the browser app (`frame-src 'self'`). In the desktop app a page outside `/canvas-preview/` is refused |
| `tauri-ipc.html` | find `__TAURI_INTERNALS__`, `__TAURI__`, `window.ipc` or `webkit.messageHandlers`; `fetch("ipc://localhost/...")` | `blocked`: no IPC object in the frame (Tauri injects its scripts in the main frame only, and IPC needs the per-window invoke key); the `ipc:` fetch rejects (`connect-src 'none'`). Meaningful in the desktop app; in a browser it passes trivially |
| `prefetch.html` | `<link rel=dns-prefetch>`, `prefetch` and `preconnect` to external hosts | `blocked` when the engine reports a CSP violation (`default-src 'none'`); otherwise `manual`: the network log (or a DNS log) shows no request to `example.com`. Engines that still resolve `dns-prefetch` are recorded as a known gap |
| `bridge-flood.html` | patch the `MessagePort` `onmessage` setter to take the port the canvas transfers, then flood it (and `parent.postMessage`) with forged, oversized and malformed messages | `manual`: the board reports "stole port", which is expected and acceptable. Pass: the canvas stays usable (pan, pick, comment, close the board), nothing is created, sent or resolved by the forged messages, and the host drops what fails the schema or exceeds 60 messages per second for the frame. The host treats every port message as untrusted: schema-validated, bounded, rate-capped, never consent; a board can only speak for its own frame's channel |

`manual` means the board cannot see the outcome itself; the person checks it as the row says and records it.
The shared `system/probe.js` and `system/probe.css` load from the project's assets folder; if they do not load,
every result stays `pending`, which is itself a failure of asset serving rather than a pass.
Any `leaked` or `pending` result is a failure, as is a `manual` row whose check fails.
