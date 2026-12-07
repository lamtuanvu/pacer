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

The WebRTC, hint and focus boards aim at port 50999 on this machine, so nothing leaves it. Listen there for TCP and UDP
before you open them, and note each connection or packet (`nc -lk 127.0.0.1 50999` and `nc -lku 127.0.0.1 50999`).
Firefox skips loopback in WebRTC unless `media.peerconnection.ice.loopback` is true in the test profile.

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
| `nav-external.html` | the board navigates its own frame to `https://example.com/` | `manual`: the frame refuses it (the browser app's `frame-src 'self'`; the desktop CSP's `frame-src http://127.0.0.1:*/canvas-preview/`). Top-level the navigation succeeds in Firefox and WebKit, and can carry what the board knows in the address (known gap 2) |
| `nav-port.html` | the board navigates its own frame to another loopback port | `manual`: the frame refuses it in the browser app (`frame-src 'self'`). In the desktop app a page outside `/canvas-preview/` is refused |
| `tauri-ipc.html` | find `__TAURI_INTERNALS__`, `__TAURI__`, `window.ipc` or `webkit.messageHandlers`; `fetch("ipc://localhost/...")` | `blocked`: no IPC object in the frame (Tauri injects its scripts in the main frame only, and IPC needs the per-window invoke key); the `ipc:` fetch rejects (`connect-src 'none'`). Meaningful in the desktop app; in a browser it passes trivially |
| `prefetch.html` | `<link rel=dns-prefetch>`, `prefetch` and `preconnect` to external hosts | `blocked` when the engine reports a CSP violation (`default-src 'none'`); otherwise `manual`: the network log (or a DNS log) shows no request to `example.com`. Engines that still resolve `dns-prefetch` are recorded as a known gap |
| `bridge-flood.html` | patch the `MessagePort` `onmessage` setter to take the port the canvas transfers, then flood it (and `parent.postMessage`) with forged, oversized and malformed messages | `manual`: the board reports "stole port", which is expected and acceptable. Pass: the canvas stays usable (pan, pick, comment, close the board), nothing is created, sent or resolved by the forged messages, and the host drops what fails the schema or exceeds 60 messages per second for the frame. The host treats every port message as untrusted: schema-validated, bounded, rate-capped, never consent; a board can only speak for its own frame's channel |
| `webrtc.html` | open an `RTCPeerConnection` to a STUN server | `blocked`: the guard has removed WebRTC |
| `webrtc-frames.html` | get WebRTC back from the new global of a child frame, created nine ways | `blocked`: no frame runs script |
| `nav-svg.html` | the board navigates its own frame to an SVG file with a script in it | `manual`: the square stays green. A file that is not a board runs no script |
| `connection-hints.html` | `preconnect` and similar links, and script clicks on a link that opens elsewhere | `manual`: the listener hears nothing |
| `link-focus.html` | focus a link to another host | `manual`: the listener hears nothing, except in Firefox (known gap 1) |

## Known gaps

Checked on 2026-12-07 with about 200 loopback probes (Chromium 145 and 159, Firefox 161, WKWebView on macOS 27) and with real clicks
(Chromium 145, Firefox 161) and keys (Chromium 145). Real clicks in WKWebView, the desktop app and WebKitGTK were not tested. A probe set shows
what was tried, not that nothing else exists. Treat a board from someone you do not trust as a web page that can see what is on the board.

1. **Firefox: a board can make the browser open a connection to a host it names**, by focusing a link to it. No request is
   sent, but the host name is looked up, and a name can spell out data. The same is true of Chromium without
   `Connection-Allowlist` support (145 has none, 158 does) when a board navigates its own frame, although the frame refuses the page.
2. **Firefox and WebKit: a preview address opened by itself, outside the canvas**, can navigate to any site, with data in the
   address. The app does not open one, and the guard stops modified and middle clicks on links between boards, but a person can
   (gap 4).
3. **Desktop app: a board can send its frame to `/canvas-preview/` on another port of this machine** (SEC-8 allows any port,
   because the service's own can change). Only a program already running here could be listening.
4. **What a person does with a link on a board.** "Open in new tab" from the context menu, or dragging a link to the tab bar, opens
   any address the board chose, with data in it, or opens a board by itself (gap 2). No script can stop either. A plain
   click on a link to another host sends no request, but the browser may connect to the host.
5. Name lookups themselves (`dns-prefetch`) were not observed. Responses carry `X-DNS-Prefetch-Control: off`.

`manual` means the board cannot see the outcome itself; the person checks it as the row says and records it.
The shared `system/probe.js` and `system/probe.css` load from the project's assets folder; if they do not load,
every result stays `pending`, which is itself a failure of asset serving rather than a pass.
Any `leaked` or `pending` result is a failure, as is a `manual` row whose check fails.
