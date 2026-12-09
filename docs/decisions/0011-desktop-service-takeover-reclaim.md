# Reclaiming a taken-over desktop service on confirmation

Date: 2026-10-28

Status: Superseded by [ADR 0036](0036-service-ownership-without-helper.md) (2026-12-09): taking over the service is a change of the recorded owner, and the app's service sync registers the service. The takeover transaction, its helper, journal, recovery job and restore proof were removed. Original status: proposed.

Context: [takeover reclaim design](../specs/2026-10-28-desktop-service-takeover-reclaim-design.md), [ADR 0001](0001-desktop-ota.md), [legacy bootstrap design](../specs/2026-10-22-desktop-legacy-service-bootstrap-design.md).

ADR 0001 says an attached or unverifiable job is never removed, and the legacy bootstrap design never stops an unsupported source by force. Both assume the service belongs to someone other than the app. A user who consented to the app's service can lose it when another build replaces the app's `~/.local/bin/pacer` link. The app cannot verify that build or prove it is idle, so under those rules desktop OTA stays unavailable with no way back.

## Decision

When the app's consent record shows the user chose the app's service, and the registered service now runs an unverifiable executable, the desktop may stop that one exact job and move its registration to the bundled signed CLI. It does this only after explicit user confirmation that names both executables and states that running work may be interrupted.

A consent record that keeps the user's own command (`keep: true`) is detected on the same terms, because an unverifiable local build there otherwise leaves desktop OTA permanently unavailable with no way out. Its offer is never shown at launch: Settings → Updates reports the unavailable updates and offers **Review service replacement**, so the same confirmation page opens only on an explicit user action. A missing consent record is still out of scope.

The change is a separate native transaction (`transaction_kind: "takeover"`), driven by the signed desktop through the bundled update helper, which verifies its parent is the signed desktop. It has its own journal and independent recovery job. The adoption engine and its authority chain are unchanged, because they require a signed source service. Before commit, failure restores the exact original registration; the restore proof is the original program's captured file and code identity plus a service answer, since an unverifiable build has no native channel. The source build is never executed by the desktop, deleted, overwritten or granted native-session or OTA authority. The repaired registration names the bundle path, not the terminal link. The confirmation is a bundled shell page, because the service's web app is served by the unverified build.

## Consequences

User confirmation replaces the admission proof for this one case, so a running task in the old build can be interrupted. The confirmation lists the work the old service reports and labels it as best effort.

Services with no consent record are unaffected: ADR 0001 and the legacy bootstrap design still apply to them. Copying builds into `~/.local/bin` no longer moves the service once the registration names the bundle path.

[ADR 0021](0021-single-installation-owner.md) lets **Use the app's service** on first run stand in for this confirmation for that launch only. The takeover then waits until no tasks or terminals are running instead of listing them.

## Alternatives considered

- Reclaim only when the old service is already stopped: safe, but leaves a running takeover permanently unrepaired unless the user knows to stop it.
- Wait for the legacy bootstrap allowlist: local and modified builds never match an official digest.
- Reuse the first-run `pacer service install`: no reservation or independent recovery on a live service.
- Add a variant to the adoption journal: the adoption helper, recovery authority and restore proof all require a release-signed source service.
