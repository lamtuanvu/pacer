# ADR 0037 — One plugin host per home; every other process is a client

Date: 2026-12-15

Status: Proposed. Accepted when the maintainer merges it. Amends [ADR 0027](0027-one-native-plugin-owner-per-home.md):
items 1 and 3 to 6 and its consequences on stdio owners, task runners and plain CLI commands are superseded; item 9
(owner credential and handshake) and the sealed-call rules stand, with the changes in decision 4.

Context: [ADR 0027](0027-one-native-plugin-owner-per-home.md), [plugin host and Rust strangler](2026-10-19-plugin-host-and-rust-strangler.md),
[ADR 0021](0021-single-installation-owner.md), [ADR 0036](0036-service-ownership-without-helper.md),
[plugin protocol](../plugin-protocol.md).

## Context

Today every TypeScript Core process starts its own plugin children, and so does each Bun worker thread inside it,
because the plugin registry is module state (`src/plugins/index.ts`) and a worker has its own modules. On a home with
the service and three running tasks that gives:

- serve's main thread, its background worker and its supervision worker, each with its own copy of every plugin
  it has called (up to three copies of `pacer-usage`, `pacer-exec-direct` and others);
- every detached task runner (`_run`) with its own three or four plugins. ADR 0027 kept this on purpose: a runner
  outlives serve, so it cannot depend on children that serve owns;
- every stdio connection and plain CLI command with its own children when no serve owner is live.

This duplication costs memory (each TypeScript plugin is a full Bun process, about 35 MB on the maintainer's machine:
84 `pacer-core` processes and 3.2 GB with nine tasks) and it leaks. When serve restarts a worker thread it never
stops that thread's plugins, and a terminated Bun worker leaves its children alive with their stdin still open, so
they never exit (finding B1 of the 2026-12-15 process investigation; seen live as several `pacer-usage` children
of one serve). A registry can also start a second child for one plugin when a stop races a start in crash backoff
(B2). Fixing each spawn site would keep the duplication and every place that can leak.

The native Rust plugin owner (`crates/plugin-runtime`, ADR 0027) already does most of what a shared host needs. It is
off by default and lives inside serve or a stdio connection.

## Decision

### 1. Process model

1. **One plugin host per pacer home.** `pacer _plugin-host` is a native process built from the Rust front door. It
   owns every plugin child of the home and nothing else does. Serve's main thread, its Bun workers, task runners,
   stdio connections and CLI commands are clients of it. No TypeScript code spawns a plugin once this lands.
2. **The host is on demand and detached, not a child of serve and not its own service.** A client that needs a
   plugin connects to `$PACER_HOME/run/host.sock`. If nothing answers, it takes `run/plugin-host.spawn.lock`,
   checks again, and starts the host from its own installation's CLI pair (ADR 0021) in a new session
   (`setsid`), with stdio closed apart from a 0600 log at `logs/plugin-host.log`. It then waits up to 5 seconds
   for the socket. Serve does this at startup, so with the service installed the host is normally up before the
   first task.
3. **Single owner by lease.** The host holds an exclusive `flock` on `run/plugin-host.lock` for its lifetime and
   writes `run/plugin-host.pid` (0600) after it binds the socket. A second host fails to take the lock and exits
   at once. The kernel drops the lock when the host dies, however it dies, so a crashed host never blocks the next.
   Serve no longer binds `host.sock`; ADR 0027's OD-7 (a second serve refused because the socket is live) becomes
   a refusal on serve's own port and service lock, not on the plugin socket.
4. **Serve restarts and updates do not touch the host.** Serve, its workers and runners reconnect after their own
   restarts. A host from an older build is retired deliberately (decision 4.6), never killed by a serve restart.
5. **Runners reach the host without serve.** A runner finds the socket from `PACER_HOME`, reads the credential from
   `run/host.key` (decision 3.2) and, if the host is gone, starts it as any client does. Serve being down,
   restarting or updating therefore no longer forces a runner to own its plugins: the reason ADR 0027 gave runners
   their own children is gone.
6. **Plugins die with the host.** Plugin children are started without detaching, with their stdin a pipe from the
   host. Both SDKs already end a plugin when its stdin closes; this ADR makes that a protocol requirement (a plugin
   exits within 2 seconds of stdin EOF). If the host exits for any reason,
   including SIGKILL, every child sees EOF and exits. The host also SIGTERMs, then SIGKILLs after 2 seconds, every
   child on an orderly exit, as the owner does today. The conformance suite gains a test that a plugin exits within
   2 seconds of EOF while a call is in flight.

### 2. Instances, concurrency and isolation

1. **One instance per plugin by default.** A `reentrant` plugin (most bundled ones, including `pacer-exec-direct`,
   `pacer-classify` and `pacer-endpoints`) runs as one child that takes concurrent calls from every client.
2. **A non-reentrant plugin gets one shared FIFO queue, not one per client.** Today each process serializes its own
   calls; now all clients share one queue per plugin, fair across connections (round robin by connection, so one
   runner cannot starve serve). Bundled non-reentrant plugins are `pacer-usage`, `pacer-planners` and
   `pacer-notify`.
3. **A pool only where a plugin opts in.** A new optional manifest field `instances` (1 to 4, default 1), allowed
   only with `reentrant: false`, lets a plugin that keeps no state between calls run as a small pool of identical
   children; the host routes each call to an idle one and starts more lazily up to the limit. This is an additive
   protocol change (ARCH-14, minor bump). `pacer-usage` is the first candidate once its readings are confirmed to
   live only in the host-side usage ledger (ADR 0035).
4. **Per-task context is per call, never per process.** It already travels in each sealed call: Core seals the
   spawn spec and the call authority (task, attempt, resources, credential bindings, deadline) and the host answers
   `capability.*` requests under that call's authority only. Capability requests that only Core can answer
   (`secrets.resolve`, `identity.sign`, `tasks.read`) go back over the connection of the client that made the call,
   as ADR 0027 already does for the door's own calls. A plugin that keeps state between calls must key it by its
   inputs; the conformance suite gains a test that two interleaved calls from different clients with different
   authorities cannot read each other's capability results.
5. **Observation generations have one feeder.** Policy plugins that subscribe to events get them from one client,
   serve's main Core, which registers as the event source with serve's internal credential. Without serve, no
   events are delivered, as today. Only one event source is accepted at a time; a newer serve replaces it.

### 3. Transport and protocol

1. **Socket.** A Unix stream socket at `$PACER_HOME/run/host.sock`, mode 0600 in a 0700 `run/` directory, with the
   deep-home rule of ADR 0027 item 5 (per-user private directory) where the path does not fit `sockaddr_un`. The
   host checks the peer's uid on every connection (`getpeereid` / `SO_PEERCRED`).
2. **Authentication.** ADR 0027 item 9 stands: a fresh 32-byte key per host start in `run/host.key` (0600, written
   by temp file and rename), and the mutual HMAC-SHA256 challenge before the first request. What changes is who
   holds the key: every client reads it from the file, including runners. Executors, hooks and plugin children
   still never get it in their environment, and Core still strips it from every child it starts. This widens no
   boundary: ADR 0027 already accepts that a same-user process can read `run/host.key`, and executors run
   unsandboxed as the same user (#918 item 3).
3. **Framing.** Newline-delimited JSON-RPC 2.0, the bridge's existing line limit, and the negotiated
   `chunkedResults` feature for large replies. The first request after the handshake is `_host.hello` with the
   client's build, protocol version and role (`serve`, `worker`, `runner`, `door`, `cli`); the reply carries the
   host's build and protocol.
4. **Request ids.** Each connection chooses its own ids. The host maps `(connection, id)` to its own id per plugin
   child, so ids never collide across clients and a reply is delivered only to the connection that asked.
5. **Calls.** `_host.plugin.call` carries the plugin id, method, params, the sealed spawn spec and call authority,
   and `deadlineMs`. Unsealed calls stay refused (ADR 0027).
6. **Cancellation.** A client sends `$/cancel {id}`. The host forwards the plugin protocol's `$/cancel` to the child,
   fails the call with `plugin_timeout` or `plugin_unavailable` and drops a late reply, as the in-process host does.
7. **Timeouts.** The host enforces each call's deadline itself, so a client that is stuck or dead cannot hold a
   queue slot past it. A non-reentrant child that does not answer within 5 seconds after `$/cancel` is restarted,
   because its queue cannot advance otherwise; that counts as a crash for the backoff.
8. **Backpressure.** Per connection at most 16 calls in flight and 64 queued; per plugin a queue limit of 64. Beyond
   that the host answers `plugin_unavailable` with "plugin host capacity exhausted" at once. A connection whose
   unread replies exceed 8 MiB is closed, failing its calls; the client reconnects.
9. **A client that dies mid-call.** On EOF the host cancels that connection's calls as in item 6, revokes their
   authorities and releases their queue slots. Two exceptions keep today's behaviour: `executor.run` is detached,
   not stopped (the executor keeps running in its own process group, and the runner or supervision re-attaches to
   its persisted run, as the protocol 1.9 restart reattachment allows); `hostRunner.stream` ends with its owner, as
   now. Stopping an executor stays an explicit `executor.stop`.

### 4. Lifecycle

1. **Lazy start.** A plugin child starts on its first call, as now.
2. **Idle shutdown.** A child with no call for 10 minutes is stopped, unless it holds an event subscription or an
   open stream. The host itself exits when it has had no client connection and no child for 10 minutes. While serve
   is up it keeps a connection, so the host lives as long as the service.
3. **Crash restart.** The owner's crash rules move to the host and become the only copy: restart after 1 second,
   doubling to 30 seconds, and `failing` after three crashes within a minute until `plugin.enable`. Clients read
   state with `_host.plugin.state`; Core keeps no crash bookkeeping of its own, which removes ADR 0027's split
   between Core's and the owner's floors.
4. **One lane per plugin id, owned by one map.** Start, replacement and stop of a lane happen under the host's owner
   lock with a generation number, and a start that loses a race terminates its own child before returning. With one
   host per home and no TypeScript spawning, a worker restart cannot leave a child behind (B1) and two starts cannot
   leave two children (B2).
5. **Host crash.** Children exit on EOF (decision 1.6). Clients see their connection drop, fail calls in flight with
   `plugin_unavailable` ("plugin host restarted"), and the next call starts a new host (decision 1.2). A call that
   is safe to repeat (`ui.render`, `usage.read`, `diagnostic.ping`, routing reads) is retried once by the client
   within its deadline; anything with effects is not. A runner in `executor.run` re-attaches to its run.
6. **Updates.** A client whose build is newer than the host's (from `_host.hello`) and that has serve's credential
   sends `_host.retire`. The host refuses new calls with `host_restarting` (retryable), lets calls finish for up to
   30 seconds, detaches `executor.run` calls, stops its children, releases the lease and exits. Clients retry
   `host_restarting` with backoff up to their own deadline, and the first retry starts the new host. Only serve
   retires a host, so an old CLI cannot bounce a newer host.
7. **Explicit control.** `pacer doctor` shows the host pid, build, clients, lanes and queue depths.
   `pacer service restart` retires the host after serve. A hung host that keeps the lock is stopped by pid from
   `run/plugin-host.pid` after a process identity check, then SIGKILL after 5 seconds.

### 5. Build on the native owner, not a new TypeScript host

The native owner already provides one lane per plugin id under an owner lock, a lane roster outside the lock for
immediate teardown, crash detection with the restart floor and `failing` rule, the HMAC-authenticated socket with
`run/host.key`, sealed `_host.plugin.call` / `find` / `stop`, capability brokers (`crates/plugin-capabilities`),
forwarding of Core-only capability requests to the calling connection, observation generations, executor run claim
and re-attach (P4d-12), and the deep-home socket rules. What it lacks: running as its own process with a lease,
serving many client connections with per-connection request mapping, fair queues and backpressure, idle shutdown,
retire on update, and being the only place crash state lives. It also does not yet carry every host-side call
option: `callNativeOwner` in `src/plugins/registry.ts` refuses calls that need progress callbacks, stream frames,
spawn admission, a pinned process or the host-issued grants (`HOST_*_ISSUER`), which is one reason runners keep
TypeScript children today. Those options become bridge messages (progress and stream notifications on the calling
connection, grants sealed into the call authority) before runners can move (step 4). That is a much smaller step than a new TypeScript
host, and it follows the decision that the end state is Rust: a TypeScript host would be built to be deleted, and
would cost a Bun process.

### 6. Migration

Each step is one PR, is live-validated (CT-11), and keeps the current path behind a flag until the last step.

1. **This ADR.**
2. **Host process.** `pacer _plugin-host` with the lease, pid file, socket, key, multi-connection request mapping,
   queues, backpressure, idle exit and `_host.retire`, built from `NativeHostSession` in `crates/plugin-runtime`
   (or a new crate if CRATE-1 requires it). Off unless `PACER_PLUGIN_HOST=daemon`.
3. **Serve and its workers become clients.** With the flag, the Rust door starts or attaches to the host instead of
   an in-process owner, and passes the socket to Core. Core and its workers already route every plugin call to
   `PACER_HOST_SOCKET` and refuse to spawn when it is set, and workers already receive the owner key, so this step
   removes the worker-thread copies and B1.
4. **Runners become clients.** The bridge carries the call options the native owner refuses today (decision 5),
   with parity tests against the TypeScript registry. Core then stops stripping `PACER_HOST_SOCKET` from runners; runners read the key, start
   the host when needed and re-attach `executor.run` after a host restart. This removes the per-task plugin sets.
5. **Stdio doors and CLI commands become clients.** Per-connection owners and their sockets (ADR 0027 items 4 to 6)
   are removed.
6. **Default on.** `PACER_PLUGIN_HOST=0` stays as an escape hatch for one minor release, then the TypeScript spawn
   path in `src/plugins/registry.ts` and `process.ts` is deleted.
7. **Pools.** The `instances` manifest field (protocol minor bump), first for `pacer-usage` if measurements show
   queueing.

Expected count with three running tasks, using the measured average of about 35 MB per TypeScript `pacer-core`
process (estimates, to be measured in step 3 and step 4 live validation; executor agents excluded):

| | Before (0.26.2) | After step 4 |
|---|---|---|
| serve | 1 | 1 |
| plugin host | — | 1 (native, ~10 MB) |
| serve plugins | 6–18 across three threads, plus leaked copies | 6–8 shared |
| per task: `_run` + `_session` | 6 | 6 |
| per task: plugins | 9–12 | 0 |
| **pacer-core processes** | **22–37 and growing** | **13–15, bounded** |
| **memory** | **~0.8–1.3 GB** | **~0.5 GB** |

Bundled plugins ported to Rust (M3) then drop from ~35 MB to a few MB each, and the shared count no longer grows
with the number of tasks.

**The hung runner (G1).** Today serve skips any task whose runner is alive, and the attempt deadline is enforced
only inside the runner. In the new model the host knows each runner connection and its calls, including when each
`executor.run` started and its deadline. Serve's supervision uses `_host.calls.list` and the task record together:
a running task past `startedAt + timeout + 5 minutes`, or whose runner has no call in flight and no progress for the
idle limit, gets `stopPending {reason: "deadline"}` regardless of runner liveness; supervision then stops the
executor through `executor.stop`, and SIGTERMs, then SIGKILLs, a runner that has not settled 2 minutes later. The
runner's plugin children no longer exist, so a hung runner holds only itself and its session.

### 7. Risks

- **One host is a single point of failure for plugin calls.** A host crash fails every call in flight at once.
  Mitigation: children cannot outlive it, the next call restarts it within seconds, idempotent reads retry, and
  executors keep running and are re-attached.
- **Head-of-line blocking** on non-reentrant plugins now shared by all clients (usage refresh behind a planner
  call). Mitigation: fair queues per connection, deadlines enforced by the host, opt-in pools.
- **State leaking between tasks** through a shared plugin process. Mitigation: authority per call, the new
  conformance test, and third-party plugins keep their existing grants; a plugin that cannot meet this can set
  `instances` and stay serial.
- **Version skew** between an updated serve and a running host. Mitigation: `_host.hello` carries builds and
  protocol, and serve retires an older host; protocol changes stay additive (ARCH-14).
- **Wider credential readers.** Runners now hold the owner key. This is within ADR 0027's accepted residual (any
  same-user process can read `run/host.key`); the security reviewer should confirm.
- **Spawn races** between clients starting the host at once. Mitigation: the spawn lock, the host lease and the
  connect-recheck loop; a losing host exits before binding.
- **Long-lived host with a leak** of its own. Mitigation: it is native, its memory is reported in `pacer doctor`,
  and serve can retire it.

## Consequences

- One copy of each plugin per home (or a declared pool), whatever the number of tasks, threads and connections.
- B1 and B2 cannot happen: no thread or runner owns children, and one owner map holds every lane.
- Crash, restart and failing state for a plugin live in one place and every surface shows the same value.
- A runner keeps working through serve restarts and updates without its own plugins.
- Plugin processes keep their caches across serve restarts, so the first calls after a restart are faster.
- Calls from runners and CLI commands now depend on the host being startable; a home where it cannot start (an
  unusable socket directory) gets `plugin_unavailable` with a doctor hint instead of a private copy.
- ADR 0027 items 1 and 3 to 6, its OD-7 socket refusal, and its consequences on stdio owners, task runners and
  plain CLI commands are superseded. Its item 2 (probe checks) applies to every client. Item 9 stands with the key
  holders widened as in decision 3.2.

## Alternatives considered

- **Point fixes** (stop a worker's plugins on restart, a generation check in the TypeScript registry). Removes B1 and
  B2 but keeps three copies in serve and a set per runner, and every spawn site can leak again. Rejected by the
  maintainer.
- **Host as a child of serve.** Simplest lifetime, but a serve restart or update takes every plugin down, so runners
  still need re-attach and the CLI without serve still needs its own children. The detached host gives both for a
  lease and a spawn lock.
- **Its own launchd service or systemd unit.** Gives restart for free, but doubles the installation, update and
  ownership surface that ADR 0021, 0034 and 0036 just reduced, on both platforms.
- **A new TypeScript host.** Duplicates the native owner, costs a Bun process, and would be removed when the core
  is Rust.
- **Plugins in the client process** (threads or wasm). Gives up process isolation (P14) for the plugins that need
  it; wasm plugins remain possible inside the host later.
- **Keep per-runner plugins** (ADR 0027 status quo) and only cap tasks (#1538). Bounds the count at three tasks but
  keeps the duplication and the leak.
