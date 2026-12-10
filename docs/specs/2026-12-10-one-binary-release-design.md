# One-binary release: manifest and artifact layout (Rust build, piece S4.D)

Date: 2026-12-10

Status: Proposed. Design piece S4.D of the Rust build. Step 3 (the installer S4.16, self-update S4.7, upgrade S4.17), step 7 (the release scripts P3, the pipeline S8.3, the desktop bundle S8.4) and every script that reads a release depend on this layout. It pairs with the [install and update design](2026-12-10-install-update-design.md). Nothing here is in force until the maintainer merges it.

## 1. Goal

A release is one native Rust executable per platform. There is no `pacer-core`, no `pacer-assistant-pacer`, no companion list, no self-repair. Existing installs keep updating: the last TypeScript release (the "bridge" updater, which already accepts a manifest without companions) must be able to install the first one-binary release, and so must the shipped desktop update helper.

Non-goals: the desktop app is not redesigned; the release workflow is not rewritten here (S8.3 does that); no new distribution channel is added.

## 2. What a release holds today

Read from `scripts/release/build.ts`, `src/update/manifest.ts`, `install.sh`, `.github/workflows/release.yml`, `desktop/src-tauri/src/{packaging,ota/updater,ota/helper_parent}.rs`.

| Piece | Today |
|---|---|
| CLI asset per platform | `pacer-<os>-<arch>`: the Rust front door, built with `cargo build --release` (Linux through `zigbuild`, musl) |
| Companion | `pacer-core-<os>-<arch>`: a Bun-compiled TypeScript executable, listed under `assets[].companions` and installed beside `pacer` |
| Native plugin sibling | `pacer-assistant-pacer-<os>-<arch>`, listed under `assets[].nativePlugins` (ADR 0031) |
| Release files | the three binaries per platform, `SHA256SUMS`, `manifest.json`, `latest.json`, Linux desktop packages (appended to `SHA256SUMS`), build provenance attestations |
| Platforms | `darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64` |
| Feeds | stable: `latest.json` (release asset); nightly: `cli-nightly.json` on the `desktop-updates` branch; both are `{"version": "<semver>"}` |
| Manifest reader | `parseManifest` in `src/update/manifest.ts`, imported by 74 build and dev scripts through `src/` |
| Integrity | `SHA256SUMS` from the same origin as the binary; no detached signature on the CLI path |
| Desktop bundle (macOS) | `Contents/Resources/{pacer, pacer-core, pacer-update-helper, pacer-release.json}`, `MacOS/pacer` (the shell), `Frameworks/libpacer-native.dylib` |
| Other consumers | `install.sh`, the npm launcher and four platform packages, the Homebrew formula and cask |

## 3. Target layout

### 3.1 Release assets (GitHub release `v<version>`)

| Asset | Content |
|---|---|
| `pacer-darwin-arm64`, `pacer-darwin-x64`, `pacer-linux-x64`, `pacer-linux-arm64` | One Rust executable each |
| `manifest.json` | See section 4 |
| `SHA256SUMS` | `<sha256>  <file>` for every file above and for the Linux desktop packages |
| `SHA256SUMS.sig` | Detached signature of `SHA256SUMS` (section 5) |
| `latest.json` | `{"version": "<semver>"}`; written only if not older than the existing one |
| Linux desktop packages | `pacer-*-unsigned.AppImage`, `.deb`, listed in `SHA256SUMS` as today |

Removed: `pacer-core-*`, `pacer-assistant-pacer-*`, and any reference to them in `manifest.json`, `SHA256SUMS`, npm packages, the Homebrew formula and desktop staging. The assistant backend is an in-process library (decision B11).

URL layout is unchanged: `https://github.com/<repo>/releases/download/v<version>/<file>`, or `<base>/<version>/<file>` when `PACER_RELEASE_BASE` or `--base` is set. The stable feed stays `releases/latest/download/latest.json`; the nightly feed stays on the `desktop-updates` branch.

**Open item for S8.3:** whether the public macOS CLI asset is Developer ID signed and notarised. Install-update spec D3 assumes the identity of the release is stable across updates; if the asset is only ad hoc signed, the code identity changes on every update and macOS may prompt again each time. The maintainer decides at S8.3. macOS CLI assets are signed before they are hashed, so the hash is of the shipped bytes. This design only requires that signing happens before `manifest.json` and `SHA256SUMS` are written, and that a staged update that already carries a valid Developer ID signature is never re-signed by pacer.

### 3.2 Build variants

The same crate builds two variants per macOS target:

- **Release CLI**: no desktop trust pins; the public asset.
- **Desktop CLI**: built with the Apple Team ID and certificate pins as compile-time inputs (today `--desktop-production`), copied into the app bundle as `Contents/Resources/pacer`. It is never published as a CLI asset.

Linux has one variant. The build sets the version and a component build identifier as compile-time inputs; there is no runtime environment switch that selects a test seam or a fixture (they are cargo features, section 8).

### 3.3 Desktop bundle (macOS)

```
pacer.app/Contents/
  MacOS/pacer                          the desktop shell (carries the desktop marker)
  MacOS/pacer-permission-setup         optional
  Resources/pacer                      the Desktop CLI (one binary)
  Resources/pacer-update-helper
  Resources/pacer-release.json
  Frameworks/libpacer-native.dylib
```

`Resources/pacer-core` is gone. `pacer-release.json` keeps `schema: 1`, `bundleId`, `version`, `arch`, `protocolMajors: [3]`, `admissionProtocol: 1`, `nativeTransportAbi: 1`, `rollbackCompatible: true` (the helper's own recovery of a failed OTA, not a return to a TypeScript release), and `fixture: false` (written at signing; the shipped `PackageMetadata` has no default for it, so omitting it makes every OTA package invalid). It drops `cliLayout: "paired"`; an absent `cliLayout` means a single CLI. `pairManifestVersion` and `pacer-pair-manifest.json` are absent.

Findings from the desktop source that bound this layout:

- `packaging.rs` and the OTA package check in `ota/updater.rs` treat a missing `cliLayout` as the legacy single-CLI layout and require `pacer-core` only when it is `paired`. A bundle without the file and without the key already passes those checks. `ota/platform.rs` verifies `pacer-core` only for `paired`.
- `ota/updater.rs` requires the feed entry to have `protocolMajors == [3]` and `admissionProtocol == 1`. Both stay.
- `ota/helper_parent.rs` proves a paired Rust front and Bun core chain, but only when the helper's parent is not the process the bootstrap names as `service`. A service that spawns the helper itself, names itself as `service`, runs `Contents/Resources/pacer` and is signed `dev.pacer.cli` with the Team skips that proof (`ota/helper.rs`). The shipped helper's checks of the new app (`platform.rs`, `updater.rs`) also accept a single CLI. Those constraints are requirements of S4.12; S8.4 only removes the dead paired code.
- The Rust service references `pacer-core` in `crates/server/src/serve/native_bundle.rs` (`owner.executable.with_file_name("pacer-core")`); S8.1 removes it.

## 4. `manifest.json`

```json
{
  "version": "1.2.3",
  "assets": [
    { "os": "darwin", "arch": "arm64", "file": "pacer-darwin-arm64", "sha256": "<64 hex>", "size": 12345678 }
  ],
  "signature": { "file": "SHA256SUMS.sig", "keyId": "<16 hex>" }
}
```

Rules:

1. `assets` has exactly the four platforms, each `{os, arch, file, sha256, size}`. `file` must equal `pacer-<os>-<arch>`; `sha256` is 64 lowercase hex; `size` is a positive integer; no duplicate platform.
2. No `companions` and no `nativePlugins`. A new reader ignores both if present (an old manifest) and a new writer never writes them.
3. `signature` is new and top-level. A new reader requires it for `update.apply` and `install.sh` ignores it. The shipped TypeScript reader reads only `version` and `assets`, so it ignores `signature`.
4. The manifest's `version` must equal the release tag's version and the `--version` of each binary. `SHA256SUMS` must list every asset with the same hash. A disagreement fails the whole update before any download is used.
5. Versions are SemVer (`MAJOR.MINOR.PATCH[-PRERELEASE]`); nightlies are `X.Y.Z-nightly.YYYYMMDDHHmm`.

### 4.1 Compatibility with the shipped TypeScript updater

The updater in the last TypeScript release (the bridge) must install the first one-binary build. Constraints, each from `src/update/update.ts` and `replace.ts`:

| What the old updater does | Constraint on the new release |
|---|---|
| Parses `manifest.json`; reads only `version` and `assets` | Keep those two keys and their shape |
| Requires `asset.file == pacer-<os>-<arch>`, a hex `sha256`, a positive `size` | Keep |
| Treats a non-empty `companions` or `nativePlugins` as a pair and calls `replacePair` | Omit both, so it takes `replaceBinary` |
| Checks `SHA256SUMS` agrees with the manifest for the asset | Keep both files, same hashes |
| Smoke-runs the staged binary with `--version` and requires the version as one whitespace-separated token | `pacer --version` prints `pacer <version>` |
| Calls the new binary's `integrations refresh --json` (unless `--no-reinstall`) | Implemented by S4.5 and returns rows without needing a service |
| Restarts the service when the registration names the updated binary | The registration keeps naming the install path |
| On macOS, runs `signStaged`, which re-signs a Mach-O with the local identity `pacer local code signing` if it exists in the login keychain, and otherwise leaves the file as downloaded | Not controllable. A user with that identity gets the Developer ID signature replaced. The first Rust start must work with either signature (S4.17 scenario 5) |
| Leaves an old `pacer-core` in place | The Rust binary deletes it on first start (B19) |

A user whose installed pacer is older than the bridge cannot update in place and does one documented manual update (B14). No final paired TypeScript release is built (B16).

## 5. Integrity and signing (B13)

Threat: the release host, a mirror, or the network path serves a modified binary together with a matching `SHA256SUMS`. A same-origin hash does not stop that.

Design:

- `SHA256SUMS.sig` is a detached Ed25519 signature of the exact bytes of `SHA256SUMS`, in the minisign format that the desktop feed already uses (verification code and the `minisign-verify` dependency exist in the desktop tree and in `scripts/release/desktop-feed.ts`).
- The signature's trusted comment is `pacer-release <version> <channel>`, where `<channel>` is the channel of the feed that offered the version: `stable` for a release published through `latest.json`, `nightly` for one published through `cli-nightly.json`. The verifier requires whole-line equality with the manifest's version and with that feed's channel. A stable release is therefore accepted by stable and nightly clients (a nightly user moves to a newer stable), while a nightly release is accepted only by a nightly client or with `--to` naming it. An older signed `SHA256SUMS` cannot be replayed for another version.
- A key dedicated to CLI releases, held as a protected secret of the release environment (`PACER_RELEASE_SIGNING_KEY` and password), separate from the desktop updater key so one compromise does not give both. The public key is compiled into the binary. The binary carries up to two public keys (current and next); the key number inside the minisign signature selects one. `signature.file` and `signature.keyId` in the manifest are advisory: the client always fetches `SHA256SUMS.sig` and refuses when the two key ids disagree. Only prehashed `ED` signatures are accepted; `SHA256SUMS` is parsed only from verified bytes and a duplicate file line is refused. Rotation ships the next key at least one release, and until a stated share of releases, before it signs. A client more than one rotation behind holds neither key; it fails closed and the message names `install.sh` as the recovery. Revocation of a compromised current key: a release signed by the next key that ships a new pair; clients that have not updated still trust the old key, and this is accepted.
- Order in the release workflow: build, write the manifest, append the Linux desktop package hashes to `SHA256SUMS`, then sign, then publish. A signature over an earlier `SHA256SUMS` is a build failure.
- Verification in `update.apply` (S4.7): signature, then manifest and `SHA256SUMS` agreement, then download size and hash, then the staged `--version`. Any failure changes nothing.
- Not signed: `latest.json` and `cli-nightly.json`. A feed can hide an update (a freeze); that is accepted. A feed that lies can offer only a release that is genuinely signed, and an automatic update goes only to a version newer than the installed one. An explicit `--to` older version is allowed and is the user's choice.
- The first hop is not covered: the last TypeScript updater and every `install.sh` install check hashes from the same origin only, so only Rust-to-Rust updates have signature protection. `install.sh` stays hash-only because the binary that would verify a signature is the thing being downloaded. It prints a note, and the first `pacer update` verifies signatures. Documented in `docs/distribution.md` by S4.16.
- Test builds (cargo feature `test-seams`) accept a test public key. A release build contains no test key and no way to select one.

## 6. Consumers

| Consumer | Change |
|---|---|
| `install.sh` (S4.16) | Download one file; verify its hash against `SHA256SUMS`; stage and rename atomically; no core file or rollback path; leave any `pacer-core` alone; same https, redirect and `PACER_RELEASE_BASE` rules |
| `pacer update` (S4.7) | Section 5. Replace in a detached `pacer _update-apply` child |
| npm launcher and four platform packages | `files: ["bin/pacer"]`; no `bin/pacer-core`; generated by a script that reads the manifest without importing `src/` |
| Homebrew formula | Single `url` and `sha256`; no `resource "pacer-core"`. The cask (desktop DMG) is unchanged |
| macOS desktop staging (`scripts/release/desktop.ts`) | Copy `pacer` and the helper; no core; write `pacer-release.json` without `cliLayout`; keep the marker check (the shell carries it, no other binary does); `desktop-sign.ts` and `desktop-verify.ts` stop expecting a paired layout |
| Linux desktop packages | Keep the bundled sidecar CLI, now one binary |
| Release scripts (P3) | Stop importing `src/update/manifest`, `src/update/signing` and friends. A small shared module under `scripts/lib/` parses and writes the manifest, `SHA256SUMS` and `latest.json`. Scripts remain Bun scripts (decision B22); they are dev tooling, not the service |
| Live harness (S8.6) | Reads the same module; builds the service from `target/`, not from `src/` |
| Rust service | `service.status`, `update.check` and `update.apply` read the same schema through one `release` module in `crates/update`; `crates/cli/src/self_repair*` is deleted |

## 7. Pieces that depend on this design

| Piece | Takes from this design |
|---|---|
| S4.16 installer | Section 3.1 and the `install.sh` row |
| S4.7 self-update | Sections 4 and 5 |
| S4.17 upgrade | Section 4.1; fixtures of the last TypeScript release layout |
| P3 scripts | Section 6; the shared module |
| S8.3 pipeline | Sections 3, 5 and the order of steps in section 5 |
| S8.4 desktop bundle | Section 3.3, the `helper_parent.rs` change |
| S8.9 upgrade matrix | Section 4.1 across both platforms and both owners |

## 8. Acceptance (release verification)

A release is publishable only if a verification script (S8.3), run on the built `dist/release/<version>` directory with no network, passes all of these. Each is also a unit test of the shared module.

1. Given a release directory, then it contains exactly the four CLI assets, `manifest.json`, `SHA256SUMS`, `SHA256SUMS.sig` and the Linux packages, and no `pacer-core-*` or `pacer-assistant-pacer-*`.
2. Given the manifest, then it has no `companions` or `nativePlugins`, has four platforms in the documented order, and each `file`, `sha256` and `size` match the file on disk and the `SHA256SUMS` line.
3. Given `SHA256SUMS.sig` and the production public key, then the signature verifies and its trusted comment names the manifest version; a changed byte in `SHA256SUMS` fails; a signature for another version fails.
4. Given each binary, when `--version` runs on its platform (darwin x64 under Rosetta), then it prints `pacer <version>` and exits 0.
5. Given the shipped TypeScript updater's `parseManifest` (kept as a test fixture of the last release) and this manifest, then it parses and takes the single-binary path (`extras` empty).
6. Given a staged macOS app, then it has no `Resources/pacer-core`, its `pacer-release.json` has no `cliLayout`, only the shell carries the desktop marker, and the desktop's own packaging check passes.
7. Given the npm package and Homebrew formula generators, then each output lists only `pacer` for its platform.
8. Given a `file://` feed built from the directory, then `install.sh` installs a working binary, and `pacer update` from a binary of an older version updates to it, in a temp install directory with the Fake service manager (S4.7 and S4.16 scenarios).

## 9. Not verified, risks

- **Old helper, new service.** Read from the shipped helper's source (unchanged from v0.22.0): it accepts a single-CLI bundle and skips the paired parent proof when the service spawns it. The unread part is the wire frames (`ota/wire.rs`) and any post-commit readiness step it runs against the new service. S4.17 scenario 6 confirms it with a helper built from the shipped tag's source with the `ota-fixture` feature; the production signed helper on a signed app stays UNVERIFIED until S8.9. No maintainer decision is needed on this path.
- **Local re-signing by the old updater** (section 4.1): determined from the code. With the identity `pacer local code signing` present it replaces the signature; without it the file stays as downloaded. The first Rust start must not depend on either (S4.17 scenario 5).
- **Quarantine** on a replaced binary (open defect 1198) needs a scenario in S4.7.
- Whether the public macOS CLI asset is notarised is the open item under section 3.1 (S8.3).
- Wire details of `ota/wire.rs` and the readiness proofs after install were not read.
