# Desktop updates never wait forever

Date: 2026-12-06

Status: Withdrawn on 2026-12-07. Three reviews found that stopping and resuming work loses or corrupts tasks and workflows. Updates wait for open work again.

Context: [Update the desktop app around running work](2026-11-25-desktop-update-with-running-work.md) (part C).

## Problem

Part C keeps survivors running through a desktop update, but every other blocker still makes the update wait with no limit:

- runners and sessions that are not survivors;
- Orca-bound work;
- stale records;
- leaked leases.

On 2026-12-06 a desktop update waited on 19 such entries while no task was running. The user had to install the app by hand.

## Decision

The maintainer set the requirement: never block an update to the latest version. Waiting is now bounded, and part C is kept:

1. **Survivors are unchanged.** Work that can hand over keeps running.
2. **Pause after 2 minutes.** Running tasks that still block are recorded, then stopped. Their leases keep blocking until their processes exit. Stored records of paused or settled tasks, runs of older attempts and Orca-bound work stop blocking.
3. **Nothing blocks after 10 minutes.**
4. **The helper contract is unchanged.** Ignored leases are removed from the admission state only when the reservation then succeeds, so the native helper still sees a reservation beside survivor leases only.
5. **Resume once nothing is in flight.** After the update commits, rolls back or is cancelled, each paused task is retried once it has stopped. This also happens when no desktop is connected. The retry keeps its worktree and gets a note saying why it was paused.

This narrows part C's "Pause agents, update, resume them" rejection. Pausing is a bounded fallback for work that cannot survive, not the default path.

## Consequences

- An update installs within about 10 minutes at most, and usually at once.
- A paused headless run restarts with a fresh prompt and the existing worktree. It does not resume its session. A forced stop can interrupt a half-finished action, which is the risk part C named.
- A paused retry counts against the task's attempt limit. A task with no attempts left stays stopped, and the service log names it.
- After 10 minutes, a hung non-survivor process keeps running old code until it exits.
