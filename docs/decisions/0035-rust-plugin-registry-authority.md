# ADR 0035 — Rust plugin registry authority and host-sealed calls

Date: 2026-12-05

Status: Proposed. Accepted when the maintainer merges it.

Source: M3 slice B0c (Rust-initiated plugin calls and plugin registry authority);
[ADR 0026](0026-native-plugin-capability-crate.md); [ADR 0027](0027-one-native-plugin-owner-per-home.md);
[ADR 0028](0028-assistant-backends.md).

## Context

With the native plugin owner on, `pacer serve` (or a self-owned stdio connection) runs a
Rust `ProcessOwner` that starts and supervises plugin children. The TypeScript plugin
registry is still the authority for everything those children mean:

- **State.** Entry discovery, refusals, crash backoff, epochs and fingerprints live in
  Core's `pluginRegistry` (`src/plugins/registry.ts`). Crash counts and readiness are
  Core memory; the owner reports exits with the private `crashed` kind and Core seals the
  next start.
- **Seals.** Core builds every `_host.plugin.call` itself: spawn spec, call authority and
  hello bookkeeping. The owner refuses an unsealed call (`-32602`) and no longer serves
  `_host.plugin.spawn` ([ADR 0027](0027-one-native-plugin-owner-per-home.md) item 9).
- **Host-held answers.** Core answers `capability.secrets.resolve`, `capability.identity.sign`,
  `$/resultChunk`, `usage.state`, issued writes, Codex-log reads, observations and the
  one-use grants on the call's bridge connection. The Keychain lookup for the assistant's
  endpoint key and the machine key stay in Core (ADR 0027, consequence on the assistant's
  endpoint key).
- **Doors.** Serve and stdio compose public `plugin.*` operations natively, then reach Core
  over `/_internal/plugins` (HTTP) or `_internal.plugins` (stdio). Flag-off
  (`PACER_NATIVE_PLUGIN_HOST=0`) still selects the TypeScript owner
  ([ADR 0027](0027-one-native-plugin-owner-per-home.md) default-on addendum).

M3 needs Rust to call any extension point of any enabled plugin with those same grants,
sealing and authority semantics, and to hold registry, config and grant authority in one
process. Keeping Core as the sealer would keep `/_internal/plugins` and the Core-side
owner client (`src/plugins/host-bridge.ts`, `PluginRegistry.callNativeOwner`) alive through
phase D. The plugin protocol schema has no method table (`docs/plugin-protocol.schema.json`
lists `$defs` only); Rust needs the extension method list and per-method `deadlineMs` to
admit calls. `pacer-plugin-runtime` is already over its planned size, so registry authority
does not grow that crate.

Open questions Q1–Q5 are answered below as the plan defaults. ADR 0027's Rust-to-Rust
`run/host.sock` owner lease is unchanged.

## Decision

1. **One Rust `PluginRegistry` per owner.** Exactly one registry holds process state for a
   set of children: the one beside the `ProcessOwner` that spawned them (serve's, or a
   self-owned stdio connection's). Every other caller (Core, an attached stdio door) reads
   that state and calls through that owner. The owner writes process state to
   `<socket>.states.json` next to the owner socket (atomic replace, mode 0600) for
   synchronous readers. No slice may leave two registries that both record crashes or
   readiness for one child.

2. **The owner seals every call itself.** `_host.plugin.call` gains a **registry form**
   `{id, method, params, deadlineMs, issue, callerMethods}`. The owner seals that form from
   its own registry. After B0c-6, a caller-built sealed form (`spawn`, `authority`) is
   refused (`-32602`, "sealed calls are issued by the owner"). `_host.plugin.find` and
   `_host.plugin.stop` remain for authenticated callers. The private `_host.*` channel
   stays private; its additions need no client protocol bump.

3. **Host-held capability methods are answered in the owner's process.** The owning door
   answers `secrets.resolve`, `identity.sign`, `$/resultChunk`, `usage.state`, issued
   `fs.write` / `fs.mkdir` / `fs.remove`, Codex-log `fs.read`, observations and the one-use
   grants (`process.stopRun`, `process.inspectRun`, `hosts.stopOwned`). `capability.assistant.tool`
   (B4-4), planner borrows (`capability.planner.run`, `capability.planner.readPriorRange`,
   `capability.process.outputChunk` under a borrow: B6-11) and `capability.orca.*` effects
   of an attempt (B3 runner / C5) stay with their caller until those slices land.
   Rust-initiated calls that need a caller-held method refuse with `plugin_unavailable`
   naming the owning slice; registry-form calls from Core keep those methods as
   `callerMethods` answered by Core.

4. **Keychain and machine-key reads move to the owning door.** The Keychain read for the
   assistant's endpoint key and the machine-key read for `identity.sign` move from Core to
   the owning door process (serve, or a self-owned stdio connection). This supersedes
   ADR 0027's "the Keychain and the machine key stay with Core" (consequence on the
   assistant's endpoint key). Endpoint keys and the machine key never appear in replies to
   plugins other than the declared one, logs, events, errors, parity fixtures or evidence
   (SEC-2). Keychain reads use `/usr/bin/security` with an argument vector (RUST-3, SEC-5);
   key files are read, never written, here. Signing format and audit follow SEC-15.

5. **Issuer claims from key holders (Q2).** A key holder (Core, an attached stdio door) may
   send `issue.issuer` naming a host-owned issuance (for example `HOST_REPORT_ISSUER`) and
   issued `resources`. The owner validates every resource with the ported `sealProvided`
   rules but trusts the issuer claim, exactly as it trusts Core's seal today (ADR 0027
   item 9: only key holders may call). Unknown issuer names are `invalid_input`. Host-owned
   issuance tokens and one-use grants are constructed only inside `pacer-plugin-registry`
   (`pub(crate)` constructors). No public API takes an issuer by name. Requiring
   issuer-bound calls to originate only in process is rejected: it would break TypeScript's
   SSH sequences until B8/B3 port them.

6. **Escape hatch timeline (Q1).** Until B0c-8 merges, `PACER_NATIVE_PLUGIN_HOST=0` still
   selects the TypeScript owner, and every PR before B0c-8 keeps flag-off behavior
   byte-identical. B0c-8 deletes `/_internal/plugins` (and stdio `_internal.plugins`) and
   therefore retires the door-side escape hatch. B0c-8 merges no earlier than one minor
   release after B0b. After B0c-8 the flag is ignored: serve and stdio print
   `pacer: PACER_NATIVE_PLUGIN_HOST=0 is retired; the native plugin owner runs` once and
   continue. The flag does not refuse to start. Holding B0c-8 until D2 is rejected (it
   would keep `/_internal/plugins` and the B1 effect kinds alive through phase D).

7. **The Core owner client is deleted at B0c-12 (Q5).** B0c-12 runs after B0c-8..11, the
   B3 runner, B10, B4-4, B6-11, B5-11 and B12, as soon as `rg` proves no TypeScript runtime
   caller remains (`src/plugins/host-bridge.ts`, `PluginRegistry.callNativeOwner`). Folding
   that deletion into D2c is rejected: D2c then only deletes Core links B0c-12 has not
   already removed (`CoreForward`, `bind_core`, leftover `_host.plugin.spawn`, connection
   sockets).

## Consequences

- A new unpublished crate `pacer-plugin-registry` (`crates/plugin-registry`, layer 7) holds
  the registry, spawn specs, call seals, host-held answers, host-initiated calls and host
  issuers (Q3). Planned budget ≤ 7,500 hand-written lines (above CRATE-1's 5,000 target,
  below the 8,000 warning line), because issuer tokens must be constructible only inside
  the crate that seals calls. Splitting host issuers into `pacer-host-runner` is rejected.
- B0c-3 adds an additive top-level `x-extensionMethods` object to
  `docs/plugin-protocol.schema.json` (Q4, ARCH-14: additive, no plugin-protocol bump).
  `cargo xtask gen` emits `pacer_plugin_protocol::EXTENSION_METHODS`. A separate
  `docs/plugin-methods.json` is rejected.
- Core becomes a thin client after B0c-6: it overlays process fields from
  `<socket>.states.json` and sends registry-form calls. The private kinds `crashed`,
  `observation_events`, `observation_read` and `observation_retired` end when the owner
  holds that state. `_host.registry.changed` carries `{id, reset, invalidate, surface?}`.
- ADR 0027's `run/host.sock` lease, peer checks, owner key and HMAC handshake are unchanged.
  Attached stdio connections keep calling through that socket; they are not forwarded over
  HTTP.
- Until B0c-8, `PACER_NATIVE_PLUGIN_HOST=0` remains the documented escape. CHANGELOG
  records both the B0b default-on and the B0c-8 retirement (REPO-7).
- Secrets stay out of the sealed call JSON: `issue.credentialBindings` carries references
  (`kind:name`); the owner resolves values in process (G4).

## Rejected alternatives

- **Keep Core as the sealer until D2.** Doors would keep composing plugin operations
  through `/_internal/plugins`, and the B1 loop-effect kinds assigned to B0c would stay
  on Core through phase D. The registry-authority move could not complete, and the
  door-side escape hatch could not retire.
- **Forward attached stdio calls over HTTP.** An attached stdio door would send plugin
  calls to serve's HTTP instead of the owner socket. That drops ADR 0027's lease: the
  attach decision, the owner key on the private channel, and same-user socket peer
  checks would be replaced by a second public-shaped path for the same children.
- **Require issuer-bound calls to originate only in process (Q2 alternative).** TypeScript
  SSH sequences that claim a host issuer would fail until B8/B3 port them. Key holders
  are already the only callers (ADR 0027 item 9).
- **Split host issuers into `pacer-host-runner` (Q3 alternative).** A sealed-token trait
  across crates would let another crate construct issuer tokens. One crate keeps the
  Rust analogue of the unexported TypeScript issuer symbols.
- **Generate a separate `docs/plugin-methods.json` (Q4 alternative).** A second artifact
  would drift from the plugin protocol schema. An additive `x-extensionMethods` key
  stays in the one schema the freshness test already covers.
- **Fold B0c-12 into D2c (Q5 alternative).** The Core owner client would survive every
  caller that B0c-12 can already prove is gone, and D2c would mix registry-client
  deletion with the remaining Core-link cleanup.
- **Refuse to start when `PACER_NATIVE_PLUGIN_HOST=0` after B0c-8 (Q1 option b).** A
  one-line warning lets existing operators and tests unset the flag without a hard
  stop, then delete it in the next slice.
