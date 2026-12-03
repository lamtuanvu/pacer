# Protocol schema and view-model packages

Date: 2026-12-03

Status: Proposed. Accepted when the maintainer merges it together with [constitution amendment 0.28.0](../../.project/constitution.md#amendment-0280--protocol-schema-and-view-model-packages).

Context: [Rust host migration design](../specs/2026-10-20-rust-host-migration-design.md) §3.2 removes `src/` from the release. Its Governance section names the default: keep zod in `packages/protocol-schema/`. Two things still block that removal:

- The zod sources for the client and plugin protocols sit in `src/api/` and `src/plugins/protocol.ts`. P11 and P14 name those files as the sources of generated `docs/*.schema.json` and the protocol docs.
- the slice plan measured `app/` importing 61 distinct `src/` modules from 132 files (25 value imports, 36 type-only). That count is UNVERIFIED here and is re-measured in slice A2a. Several app types are `z.infer` results of schemas that would move with the protocol, and the view vocabulary and pure client helpers are plain TypeScript that has no Node dependency.

Decision:

1. `packages/protocol-schema/` (`@pacer/protocol-schema`) will hold the zod schemas that the client protocol and the plugin protocol are generated from (slices A1a and A1b). `scripts/protocol-doc.ts` and `scripts/plugin-protocol-doc.ts` then read from it. Parts they still read from `src/api/v2-compat` and `src/api/protocol` (`httpStatus`, `PREVIOUS`) stay where they are until A4b and D3. The generated `docs/*.schema.json` and protocol docs stay byte-identical.
2. `packages/view-model/` (`@pacer/view-model`) holds the client-neutral view vocabulary, the wire result types and the pure client helpers that `app/` uses. Node-only modules are not moved; their types are split out or the consumers keep importing them from `src/` until the slice that owns them.
3. Packages never import `src/`. Each package has a guard test that fails on any bare specifier outside its allow-list, any `import type`, and any `import("…src/…")` type expression.
4. `src/` keeps the old paths as shims that only re-export from the package (`export * from` and `export type { … } from`). Callers and tests do not change. The shims are deleted in phase D3.
5. The embedded web asset manifest moves from the generated `src/app/assets.generated.ts` to the tracked `app/assets.generated.json`, which the Rust server reads at build time. `src/app/assets.generated.ts` becomes a shim that imports it. This is slice A3 and is not part of this decision's first PRs.

This decision changes no protocol, no generated output and no runtime behavior.

Consequences:

- Two workspace packages appear in `bun.lock` when they are created. Each pins `zod` to the root version so only one copy exists.
- `scripts/ci/changes.py` must be extended with the new paths in the slice that creates each package (G6): today every `packages/` path selects the `bun`, `rust`, `codeql` and `e2e` jobs and never `ui`, so `packages/view-model/` needs `ui` added in A2a.
- Rust keeps reading `docs/*.schema.json` through `cargo xtask gen`. No Rust type is generated from TypeScript.
- The shims add one indirection layer for one release cycle of M3. The phase D gate counts them until they are gone.

Alternatives considered:

- Generate the protocol from Rust types. Rejected: it reverses the source of truth that P11 and P14 record and would change the plugin SDK contract in the same PR.
- Copy the schemas into the plugin SDK. Rejected: it creates two sources that drift, and the freshness test would have to cover both.
- Move the whole `src/api/` directory. Rejected: it moves Node-only handlers into a package that `app/` builds for the browser.

Revisit when: phase D3 deletes `src/`, or a schema needs a Rust-only source.
