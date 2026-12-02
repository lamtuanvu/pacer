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
| (v) in-tree emulator on `vte` | Not measured in B5-1; it is the first milestone of B5-2 |

## Decision (proposed)

Build `pacer-screen`, an in-tree xterm-compatible emulator on the `vte` parser (MIT/Apache-2.0, crates.io, 0.15.0), and gate it with `scripts/replay-gate`:

- The target is xterm.js 6 with its default UnicodeV6 provider. Widths come from a table generated from the oracle.
- Parity means H1-H11 of the gate: source state, replay restored in xterm, Chromium pixels, restore of TS checkpoints (held to xterm's own restore of them), continuation after restore, chunk independence, query replies, widths, resize, differential fuzz and plain text.
- An `@xterm/*` upgrade regenerates the oracle (`oracle.ts --write`); the gate must stay green before the upgrade lands.
- B5-2 does not merge until `report.json` shows `PASS` against the committed oracle with a browser present and 2,000 fuzz streams. If the emulator cannot reach that within the B5-2 time box, the slice stops and goes to the maintainer (`pacer task request-review`) with the report.

Options (i) and (ii) stay open only if a maintainer prefers a fork over an in-tree emulator; the gate evaluates either through the same driver protocol.

## Consequences

- No engine dependency is added by B5-1.
- `pacer-screen` becomes a maintained terminal emulator. That cost is accepted because every published engine needs a width patch and several semantic patches, and the oracle makes the in-tree engine measurable.
- The gate records two TS checkpoint defects (scroll region without DECOM, background-erased rows). They are deleted with `src/session/screen.ts` in B5-11, not fixed separately.
- Pixel parity covers the default xterm.js renderer only. The canvas and WebGL addons are UNVERIFIED.
