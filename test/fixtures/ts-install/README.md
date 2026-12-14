# TypeScript cutover installation

Reconstructed from the 0.22.0 TypeScript source layout at base 1e96243b4;
no installed application or account state was read or copied. These are format
recordings, not claims that 0.22.0 is the final published TypeScript release.

Sources: `install.sh`, `src/update/update.ts` (empty extras uses `replaceBinary`),
`src/update/replace.ts`, `src/install/manifest.ts`, `src/install/undo-store.ts`,
`src/install/owner.ts`, `src/service/index.ts`, `src/update/desktop/admission.ts`
and `scripts/lib/release-manifest.ts`. The macOS recording retains the earlier
Background policy to exercise re-registration; Linux records the systemd layout.

The harness substitutes `$HOME`, `$PACER_HOME`, `$BIN`, `$APP`, `$LABEL`, `$PORT`
and `$AT` into a private temporary root. `$AT` is refreshed to stay within the
seven-day undo window. Hashes describe the exact recorded settings bytes.
`admission.sql` plus `admission-state.json` reconstruct the SQLite file with the
shipped table and JSON row, rather than committing machine-dependent DB bytes.
The old pair is represented by a launcher and companion that invoke the actual
TypeScript updater through `bridge.ts`. The replacement is the built Rust CLI.
The release manifest records both platform pairs; the upgrade feed deliberately
omits companions and nativePlugins, as required for the bridge path.

Run the acceptance scenario with `PACER_ACCEPTANCE_PACER` pointing to a worktree
binary built with `--no-default-features --features test-seams`, and
`PACER_ACCEPTANCE_BUN` pointing to Bun. Set the normal Cargo isolation variables
and install the locked Bun workspace dependencies first. Companion deletion is
compiled out of coexistence builds, even when their runtime `PACER_CORE` is off.
