# ADR 0032 — Native terminal screen

Date: 2026-12-03

Status: Proposed

Source: M3 slice B5-1 (replay gate harness); M3 plan "B5: sessions"; [ADR 0021](0021-single-installation-owner.md) for the single-binary direction.

## Context

The session host keeps a terminal screen so that a viewer that joins late, a recording that is replayed, and the direct executor's limit detection all see what a terminal would show. Today that is `src/session/screen.ts`: `@xterm/headless` 6.0.0 plus `@xterm/addon-serialize` 0.14.0, patched for DECOM, DECSTBM and DECTCEM. The browser terminal (`app/src/term/term.tsx`) is xterm.js 6 with its default UnicodeV6 width provider and no Unicode11 addon. Removing the TypeScript core (M3 D) needs a Rust screen with the same behavior.

M2 recorded that no vt100-based export passes (README of `scripts/replay-gate`): six native source-state failures on 24 synthetic streams (insert mode, SGR 9, ZWJ cursor, wide-edge wrap, origin mode, autowrap off). B5-1 turned that spike into a reusable gate and measured more.

## Evidence (B5-1 gate, `scripts/replay-gate`)

- **Widths.** xterm UnicodeV6 and `unicode-width` 0.2.3 disagree on 15,883 code points (14,858 on 0.2.2, which `vt100` 0.18.1 pins) (for example U+00AD, U+0600-0603, U+0487). Any engine built on a published crate needs its own width table generated from the oracle (`xterm-unicode-v6-widths.json`, 158 ranges), which means patching the crate.
- **The TS checkpoint is lossy.** Against the extended corpus, `SerializeAddon` plus the `Screen` patches lose the scroll region unless origin mode is on (`reverse-index-region`) and the background of erased rows (`bce-erase`). On 1,960 seeded fuzz streams the TS checkpoint fails state parity on about 80 percent of them, almost all for those two causes. A native engine therefore has to serialize margins and erased-cell backgrounds to pass; matching the TS checkpoint is not the bar.
- **xterm is not chunk independent.** ZWJ sequences split across writes change xterm's state (`emoji` at chunk size 1), and xterm.js 6.0.0 throws from its write timer on about 2 percent of fuzz streams. The gate compares each engine with xterm at the same chunking and excludes crashing streams.
- **`wezterm-term` is not on crates.io** (checked 2026-12-03), so it fails the governance rule against git dependencies.

## Options

| Option | Result |
| --- | --- |
| (i) `vt100` 0.18.1, forked | Parser drops IRM, SGR 9 and autowrap-off, wide-edge and ZWJ policy differ, no margins or tab stops in its public state; every fix is a fork patch |
| (ii) `alacritty_terminal` 0.26 | Parser handles IRM, SGR 9, DECOM and DECAWM (M2 probe); width needs a patch; reflow, wrap and ZWJ cursor rules differ from xterm (ZWJ cursor 14 versus 12 in M2); no state probe was run in B5-1 |
| (iii) `wezterm-term` | Eliminated at stage 0: not published |
| (iv) layer over `vt100` | Eliminated at stage 0: cells are placed before the layer sees them, so IRM, SGR 9, DECAWM and width need shadow state that duplicates the engine |
| (v) in-tree emulator | Measured in B5-2 (below) |

## Decision (proposed)

Build `pacer-screen`, an in-tree xterm-compatible emulator, and gate it with `scripts/replay-gate`. It has no dependencies. B5-2 replaced the planned `vte` parser with a port of xterm.js's own parser table and UTF-8 decoder, because the gate compares against xterm's quirks (a ZWJ split over three writes is lost, print runs end at a chunk boundary, a parameter overflow rule) and `vte` would need a patch for each:

- The target is xterm.js 6 with its default UnicodeV6 provider. Widths come from a table generated from the oracle.
- Parity means H1-H11 of the gate: source state, replay restored in xterm, Chromium pixels, restore of TS checkpoints (held to xterm's own restore of them), continuation after restore, chunk independence, query replies, widths, resize, differential fuzz and plain text.
- An `@xterm/*` upgrade regenerates the oracle (`oracle.ts --write`); the gate must stay green before the upgrade lands.
- B5-2 does not merge until `report.json` shows `PASS` against the committed oracle with a browser present and 2,000 fuzz streams. If the emulator cannot reach that within the B5-2 time box, the slice stops and goes to the maintainer (`pacer task request-review`) with the report.

Options (i) and (ii) stay open only if a maintainer prefers a fork over an in-tree emulator; the gate evaluates either through the same driver protocol.

## Result of B5-2

`pacer-screen` (`crates/screen`, about 3,500 lines with the generated width table) against the committed oracle, Chromium present (the installed Google Chrome), 2,000 fuzz streams:

| Check | Result |
| --- | --- |
| H1 source state, H5 continuation, H6 chunk independence, H7 replies, H8 widths, H9 resize, H11 plain text | pass |
| H3 Chromium pixels (fixed corpus) | pass |
| H10 differential fuzz (state of all 2,000 streams equals xterm's) | pass |
| H2, H4 replay round trip, fixed corpus (39 streams, including both recorded TS checkpoint defects) | pass |
| H2, H4 replay round trip, fuzz | 1,952 of 2,000 pass; 48 fail |

xterm's own serializer fails 1,560 of the same 2,000 streams. The native serializer fixes its defects (background-erased rows, 256-colour indexes below 16, SGR 22 clearing dim with bold, the pen leaking from the normal into the alternate buffer, cursor in the pending-wrap column, loose joiners, wrapped rows of only erased cells, and empty cells that keep a pen). The 48 left are streams where the source state holds something no byte stream can write directly: an erased last cell with the cursor in the pending-wrap column (5), an empty cell that keeps a pen next to a wide character (27); the remaining 16 were not classified one by one. State parity holds on all of them (H10); only restoring the replay is inexact.

The slice therefore does not meet the merge condition above (`PASS` on 2,000 fuzz streams). It goes to the maintainer with the report: accept the 48 residual streams as known limits, or direct more serializer work for them.

## Consequences

- No engine dependency is added by B5-1 or B5-2.
- `pacer-screen` becomes a maintained terminal emulator. That cost is accepted because every published engine needs a width patch and several semantic patches, and the oracle makes the in-tree engine measurable.
- The gate records two TS checkpoint defects (scroll region without DECOM, background-erased rows). They are deleted with `src/session/screen.ts` in B5-11, not fixed separately.
- Pixel parity covers the default xterm.js renderer only. The canvas and WebGL addons are UNVERIFIED.

### Limits for hostile output (B5-2 review)

The screen holds untrusted executor output, so it departs from xterm.js (which runs in a tab) where xterm would loop or grow without bound: `Screen` clamps columns to 2,000, rows to 1,000 and scrollback to 50,000 lines (at most 2,000 x 51,000 cells); insert/delete lines and scroll up/down cap the count at the screen height; forward/backward tab stop when the column no longer moves; repeat (`CSI b`) caps the count at the buffer's capacity, keeping the column phase; an OSC payload over 10,000,000 characters is dropped (xterm.js `PAYLOAD_LIMIT`). `tests/hostile_input.rs` covers each limit and the reverse-index panic.
