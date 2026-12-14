# TypeScript cutover installation

The last published TypeScript release tag present in git is **v0.22.0**, commit
`82b4b1aa1fac859ce70b511175a9e02d8ca6550d` (the highest stable version in
`git tag -l 'v0.*' --sort=-version:refname`). These sanitized reconstructions
come from that tag; no installed application or account data was copied.
This identifies the release source, not a recording of shipped native helper execution.

`pinned.ts` checks the tag's commit, lists its source paths with `git ls-tree`,
and reconstructs each with `git show v0.22.0:<path>` in the disposable HOME.
The checkout is never changed. The bridge imports only this immutable source tree;
external dependencies come from the locked workspace installation, while workspace
`@pacer` packages resolve to the reconstructed release packages.

Sources at the tag: `install.sh` (pair layout), `src/update/{update,replace,manifest}.ts`
(single-binary empty-extras replacement), `src/commands/update-refresh.ts`,
`src/service/index.ts`, `src/install/{manifest,undo-store,owner}.ts`,
`src/update/desktop/{admission,types,store}.ts`, and `scripts/lib/release-manifest.ts`.
The acceptance bridge checks both platform registrations against the tagged TS
renderers (plist dictionaries and exact Linux unit bytes), validates the four-platform
release manifest with the tagged parser, reads the install/owner records and private
undo before-image with tagged readers, and parses the desktop/admission records with
the tagged schemas. The Standard plist is the release format; the synthetic Background
plist remains extra historical coverage and its policy is checked separately.

The harness substitutes `$HOME`, `$PACER_HOME`, `$BIN`, `$APP`, `$LABEL`, `$PORT`
and `$AT` under private roots. `$AT` stays within the seven-day undo window.
Hashes cover the exact settings bytes. `admission.sql` and `admission-state.json`
reconstruct SQLite, including an existing reservation and survivor lease; both
must survive two Rust starts. Files/directories retain 0600/0700. The desktop record
is also read with the native Rust reader. No production credentials or hosts are used.

The launcher/core shell pair models the installed pair's forwarding layout and invokes
the tagged updater with Bun. The default case runs tagged integration refresh,
strategy migration and `restartAfterUpdate` binary/registration decisions in order.
The legacy integration record intentionally lacks a resolvable folder: the real
replacement reports the expected conflict, preserves custom settings and undo, and
still reaches the tagged restart decision. This verifies the ordinary update
orchestration and fail-closed refresh, rather than a successful integration rewrite.
Only process/service-manager effects are redirected to the sandbox replacement and
Fake manager. A second case retains explicit `noReinstall`. The replacement feed
contains only the Rust CLI, without companions or native plugins. Fake activation
and private HTTP health are acceptance evidence, not native launchd/systemd evidence.

Run `ts_upgrade` with `PACER_ACCEPTANCE_PACER` pointing to a worktree binary built
with `--no-default-features --features test-seams`, and `PACER_ACCEPTANCE_BUN`
pointing to Bun. Install locked Bun dependencies first and set Cargo isolation.
Companion deletion is compiled out of coexistence builds even with runtime core off.
