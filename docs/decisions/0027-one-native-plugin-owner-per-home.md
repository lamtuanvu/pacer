# ADR 0027 — One native plugin process owner per home

Date: 2026-11-12

Status: Proposed. Accepted when the maintainer merges it.

With the native plugin host on (`PACER_NATIVE_PLUGIN_HOST=1`), `pacer serve` runs a Rust
`ProcessOwner` that starts and supervises plugin children. It publishes that owner on
`$PACER_HOME/run/host.sock`, and passes the socket to its TypeScript Core child as
`PACER_HOST_SOCKET`. A Core with that variable set refuses to start plugin children itself
and sends every plugin call to the socket.

The stdio front door (`pacer api --stdio`) left plugin operations in TypeScript, with the
note "no second process owner". That note recorded the earlier per-connection design; it
was not a project rule. For M2 wave 3 the maintainer decided (OD-2) that the stdio front door
answers plugin operations natively and owns plugin children per connection. That decision
also requires a stdio owner to coexist with a serve owner on the same home without two owners
racing the same plugin children.

## Decision

A pacer home has at most one native plugin owner that other front doors attach to. A live
`run/host.sock` is that owner's lease.

1. **Only serve binds `run/host.sock`.** A live socket means an owner exists. A socket that
   refuses connections is stale and the next serve replaces it. The socket always stays in the
   home, and serve refuses a `host.sock` path longer than 103 bytes before it creates anything,
   so a home that deep cannot run a flag-on serve.
2. **A stdio connection decides once, before its Core child starts.** It probes
   `run/host.sock`. The run directory must be a real directory owned by the current user with
   no group or other access, the socket must be owned by the same user, and the process that
   accepts the connection must run as the same user (peer credentials).
3. **Live owner: the connection attaches.** Its Core child gets
   `PACER_HOST_SOCKET=<home>/run/host.sock`, and the door starts no children. The door still
   composes every public plugin operation natively (admission, epochs, manifest checks). Plugin
   calls go through a sealed `relay` kind on the private stdio channel: Core runs its existing
   sealed owner call against the serve owner (until B0c-6; the
   [registry-sealed calls addendum](#addendum-registry-sealed-calls-2026-12-05) then has
   the owner seal registry-form calls). `plugin.disable` and `plugin.remove` stop a
   running child with one `_host.plugin.stop` frame on the owner socket, after checking the
   peer's user again and proving serve's credential (item 9).
4. **No live owner: the connection owns its children.** It starts a `ProcessOwner` and a
   bridge listener on its own `run/s<12-hex>.sock`, and its Core child gets that socket. Its
   plugin calls go through the same `relay` kind, to that socket. Until B0c-6 Core still
   seals those calls; after B0c-6 the owning connection's registry seals the registry form
   ([addendum](#addendum-registry-sealed-calls-2026-12-05)). Only same-user peers that
   prove the connection's credential (item 9) are served. When the connection ends, or the
   door receives SIGTERM, the door closes the listener, removes the socket and stops the
   children it started.
5. **A deep home's connection socket goes to a private per-user directory.** When
   `run/s<12-hex>.sock` would be longer than 103 bytes (the `sockaddr_un` limit on macOS; Linux
   allows 107), the connection binds in `<user dir>/pacer-<hash>/` instead. `<user dir>` is the
   operating system's private directory for the user: `confstr(_CS_DARWIN_USER_TEMP_DIR)` on
   macOS (read through `/usr/bin/getconf`, since the workspace forbids unsafe code) and
   `$XDG_RUNTIME_DIR` on Linux, never a shared `/tmp` name or `$TMPDIR`. `<hash>` is a 64-bit
   FNV-1a hash of the canonical home, so each home gets its own directory. The door checks
   `<user dir>` with `lstat`, creates `pacer-<hash>` with mode 0700 and checks it again: each
   must be a real directory, not a symlink, owned by the current user, with no group or other
   access. If there is no such directory or a check fails, the connection refuses to start
   and names `PACER_NATIVE_PLUGIN_HOST=0` and a shorter `PACER_HOME`. Homes whose `run/` path
   fits keep their socket in `run/`.
6. **Connection sockets are private and swept.** Every socket is bound in a directory checked
   as above, then set to 0600 by path; the process umask is never changed. Before binding, the
   door removes stale connection sockets in that directory: `s<12-hex>.sock` sockets owned by
   the current user, never symlinks, older than ten seconds (so a socket another connection is
   binding right now survives), that refuse connections.
7. **A probe the door cannot trust is not attached.** If another user owns the run directory
   or socket, or the directory is open to others or is a symlink, the door prints a warning
   and owns its children instead.
8. **Without the native host flag**, stdio composes plugin operations natively through the
   TypeScript Core child, which stays the process owner, exactly as HTTP does flag-off. The door
   removes an inherited `PACER_HOST_SOCKET` from that Core child, so a shell started under a
   flag-on serve that sets `PACER_NATIVE_PLUGIN_HOST=0` gets TypeScript ownership rather than a
   socket the door never checked. Scoped work connections (`PACER_WORK_GRANT`) forward every
   operation and keep their environment.
9. **Only Core may call an owner (#918).** Same-user peer credentials are not enough: any
   process the user runs could otherwise start, stop or replace a lane, or call a plugin.
   - *Issue.* Every owner start draws a fresh 32-byte random key. Serve's owner writes it to
     `run/host.key` (0600, through a 0600 temporary file and a rename inside the 0700 run
     directory) once `host.sock` is bound, and removes the file at shutdown if it still holds
     this start's key. An owning stdio connection keeps its key in memory only.
   - *Transport.* The owner hands the key to its own Core child on Core's stdin, never in its
     environment, because any same-user process can read another process's initial environment
     (`sysctl(KERN_PROCARGS2)` on macOS, `/proc/<pid>/environ` on Linux), sandboxed or not.
     `PACER_HOST_SOCKET` stays in the environment; it is not a secret. The stdin frame carries
     Core's other secrets as well: serve's per-generation internal bearer (once
     `PACER_INTERNAL_TOKEN`) and the stdio door's config-sync key (once
     `PACER_NATIVE_CONFIG_SYNC_KEY`). The frame is `pacer-core-secrets/1 <length>\n` followed by
     that many bytes of JSON, announced by the non-secret `PACER_CORE_SECRETS=stdin/1`. Core reads
     exactly those bytes once, at startup, before anything else reads stdin, and refuses to start
     when the frame is missing, malformed or repeats a key, when stdin is a terminal, or when no
     frame arrives within 10 seconds. Doors drop an inherited announcement from every other
     child, so only a parent that writes a frame announces one. The door and Core must come from
     the same build; a Core that sees another frame version, or an older door's environment
     secrets, says so. A signed paired Core receives the descriptor byte on its parent channel,
     authenticates the channel and acknowledges; serve writes the frame only after that
     acknowledgement. An attaching stdio connection reads `run/host.key` after the
     peer check in item 2: the file must be a regular file opened without following symlinks,
     owned by the current user with no group or other access, and written no earlier than the
     socket. It waits up to 2 seconds for a restarting serve to publish it; otherwise it treats
     the owner as untrusted (item 7). It hands the key to its Core child and uses it for its own
     `_host.plugin.stop` frames. A door strips an inherited key from every Core child's
     environment, and serve strips it before deciding whether to start an owner.
   - *Who holds it.* Core reads the key from its stdin frame as its first step, before it
     starts anything, and keeps it in memory. It also removes all three secret names from its
     environment, whether or not a frame came, so nothing it spawns inherits them. It passes
     the key to its own worker threads (task supervision and background work, which run stop
     reconciliation and periodic plugin calls) and to nothing else. Plugin children, `_run`
     runners, executors and hooks never inherit it; executor environments also drop it
     explicitly. Another same-user process can still read `run/host.key`; the consequence on the
     assistant's endpoint key below states that accepted residual and its follow-ups.
   - *Verification.* Before its first request, each connection runs a mutual HMAC-SHA256
     challenge. The caller sends a nonce, and the owner answers with its own nonce and a proof
     over both. The caller checks that proof in constant time and only then answers with its
     own proof, under a different label. The key never crosses the socket. A caller sends no
     request, and answers no forwarded capability request, to an owner that cannot prove the key.
     The owner refuses any other first frame, a wrong proof, a line over 4 KiB or a handshake
     slower than 10 seconds with `-32001 unauthorized`, and closes the connection.
   - *Rotation.* A new owner start means a new key. An attached connection keeps the key it
     started with. After its serve restarts, the new owner proves its new key first, so the
     connection's Core and door reject that owner before they send anything else: plugin calls
     and stops fail with `plugin_unavailable` and a hint naming both causes. Either the service
     restarted, so reconnect, or the socket is not this connection's plugin owner.
   - *Narrower bridge.* A live owner refuses an unsealed `_host.plugin.call` with `-32602`,
     and no longer serves `_host.plugin.spawn`. Until B0c-6 the sealed form is Core's spawn
     spec and call authority; after B0c-6 the owner seals the registry form and refuses a
     caller-built `spawn`/`authority` ([ADR 0035](0035-rust-plugin-registry-authority.md)
     decision 2; [addendum](#addendum-registry-sealed-calls-2026-12-05)).
     `_host.plugin.find` and `_host.plugin.stop` remain for authenticated callers.

The private stdio channel is `_internal.plugins`. Core answers it only when the request
carries the connection's sync key (which the door hands Core in the stdin frame of item 9,
never in its environment), the session negotiated protocol 3, and no work grant is set. It
carries the same request kinds as HTTP's `/_internal/plugins`.
`relay` is every door's own plugin call with the native host on: serve's door sends it over
`/_internal/plugins`, and an attached or owning stdio connection over `_internal.plugins`.
Core runs its sealed owner call on its own `PACER_HOST_SOCKET`, which is that door's owner,
and refuses `relay` when it has no owner socket. Core refuses `crashed` without an owner
socket and on an attached connection, because serve's owner reports its children's crashes
to serve's Core.

## Consequences

- Stdio and serve never race one plugin child on the same home. When serve is live, every
  stdio connection uses serve's children.
- Two stdio connections on a home without serve each own their children. This is the same
  duplication any two TypeScript Core processes have today. Durable plugin state still goes
  through the existing `plugin-settings` and `plugins` locks and the settings revision check.
- The attach decision is final for a connection. If serve starts after a connection decided
  to own, both owners run until that connection ends; serve is never blocked by it, and the
  next connection attaches.
- An attached connection whose serve exits gets `plugin_unavailable` with the hint "Restart the
  pacer service." until it reconnects. One whose serve restarted gets the reconnect hint of
  item 9.
- Crash counts, restart counts and a child's lifecycle state stay in each Core's memory. The
  owner reports each crash of a child it did not stop to the Core of the door that owns it, with
  the private `crashed` request kind, and Core records it as the TypeScript owner records an
  exit: `restarts`, `error`, the restart backoff (1 s, doubling to 30 s) and `failing` after
  three crashes within a minute. Core seals the earliest next start in `spawn_spec`, and the
  owner waits for it. An attached connection's Core is not told: its `plugin.list` can show a
  child the service runs as `idle` until it has called it, and its `plugin.doctor` can show
  different `restarts` than serve's. The owner therefore keeps its own restart floor per plugin
  with the same ramp and the same `failing` rule: after three crashes within a minute it starts
  the plugin again only once it is enabled. So no door restarts a crash-looping child faster
  than the owning door, or a failing one at all. A native `plugin.enable` through the owning
  door clears the floor. An enable through an attached connection, or forwarded to TypeScript
  (`PACER_FORWARD_OPS`), clears only that Core's state, so the owner keeps its floor and its
  failing mark (known limit). A restart of the owning door's Core child does the same: the new
  Core starts with no crash state, while the owner keeps refusing a failing plugin until a native
  `plugin.enable` through that door. A report that reaches the owning door while its Core
  restarts is dropped, not retried; that crash counts only toward the owner's floor.
- Serve shutdown and an owning connection's end (EOF or SIGTERM) stop accepting new starts and
  send each child SIGTERM at once and SIGKILL 2 seconds later, before the socket is removed. A
  plugin call in flight does not delay this: the owner reaches its children through a lane
  roster kept outside the owner lock, no call holds that lock while it waits for its plugin,
  and the call fails with `plugin_unavailable` once its child exits. On EOF the connection
  first lets its in-flight plugin operations answer, as it does for every request. A child
  that closes its output while still running gets the same SIGTERM, then SIGKILL.
- With the native host on, `plugin.doctor` reports `pid: null` for owner-supervised children on
  both front doors, because Core's snapshot does not know the owner's process IDs.
- A deep home keeps native stdio ownership, but its connection sockets live outside the home,
  where `pacer doctor` does not look yet. A temporary-file cleaner that removes a long-lived
  connection's socket makes that connection's Core plugin calls fail until it reconnects.
- A deep home cannot run a flag-on serve, because `host.sock` must stay in the home as the
  owner lease. PR 7 decides how such homes run the service before the flag turns on by
  default.
- Plain CLI commands start their own Core and, flag-on, still start TypeScript children beside
  a live serve owner. This is a known limit for this wave.
- Detached task runners (`_run`) are the same kind of Core. Core removes `PACER_HOST_SOCKET`
  from every runner it starts, on serve and on attached and self-owned stdio connections, and
  no runner inherits the credential (item 9), so a runner owns its plugin children as it does
  with the flag off. An attempt therefore keeps its
  executor plugin, and the host-side `executor.run` options the owner bridge does not carry,
  when the connection that dispatched it ends or the service restarts. While a runner is alive,
  a plugin can run under two owners on the home: the runner's and the door's. This extends the
  plain CLI known limit to runners.
- **OD-7.** The maintainer decided that a second serve on a home whose `run/host.sock` owner is
  live refuses to start, instead of falling back to TypeScript ownership. A flag-on serve on
  another port that finds the socket live waits up to 5 seconds (`PACER_SERVE_OWNER_WAIT_MS`),
  checking every 250 ms, so a restart whose old serve is still stopping goes through (the old
  serve frees its port before the socket). While the owner still listens on the port, a second
  serve on that same port fails to bind first and exits 1. If the owner is still
  live it exits with code 3 and "another pacer owns the plugin host socket at `<path>` (pid N):
  stop the other pacer (pacer service stop) or wait for it to exit". The owner writes its pid
  to `run/host.sock.pid` (0600) and removes it at shutdown. `pacer doctor` reports a live socket
  with that pid and a stale one as replaced at the next start. A hung owner that keeps its
  socket live keeps a new serve from starting until it is stopped; launchd keeps retrying the
  service, so a restart converges once the old process exits.
- **Owning calls.** Core seals into each `call_authority` whether TypeScript would give the call a
  call authority (`owning`, the registry's `needsAuthority`) and whether an installed plugin
  granted `net.http` may use a declared `*` host scope (`explicitWildcardGrant`). It issues no
  path or host from the manifest. Outside an owning call the owner refuses every scoped
  capability with TypeScript's `scoped capability requires an active owning call`. A missing or
  malformed seal grants neither (maintainer decision Q4 on the refusal text).
- **The assistant's endpoint key crosses the owner (maintainer decision Q1).** Core answers
  `capability.secrets.resolve` itself when the plugin declares it, and `capability.identity.sign`
  on every call it makes, so an undeclared signing request is refused and audited in Core as
  flag-off does. The owner forwards the request on the bridge connection of the call that issued
  it, and Core runs its flag-off check (`assistantSecret` admits only `pacer-assistant` and its
  chosen endpoint account's key, the Keychain lookup stays in Core; signing keeps the machine key
  and the audit in Core) until B0c-4; [ADR 0035](0035-rust-plugin-registry-authority.md)
  decision 4 then moves those reads into the owning door process. The resolved key crosses only that connection (0600 socket, same user)
  and the child's stdin, as the reply to the child's own request. The owner keeps nothing and
  logs no frame. Endpoint and classifier calls that carry credential bindings stay refused.
  Item 9 closes the residual risk of this decision (#918). Before it, a same-user process could
  reach the resolved key or a signature: it could put its own process in the assistant's or a
  signing plugin's lane (the bridge's unsealed spawn and stop, or a lane it started first), or
  stand in for the socket, and Core then answered that process. Now a peer without the key
  cannot start, stop or call into a lane, and Core sends nothing to an owner that cannot prove
  the key. The accepted residual is a same-user process that reads `run/host.key`, or replaces
  a socket in `run/` or in the per-user directory of item 5. Such a process can also relay
  without learning the key: it accepts Core's connection on the replaced path, dials the real
  owner and passes the handshake lines through, so both sides verify, and it then sees and can
  alter the session. Any such process could already read the same secrets: the Keychain items
  have no access list, and file and environment keys are readable by the same user. Core's
  initial environment is no longer a route: the key travels on Core's stdin (item 9). Follow-ups:
  - a peer check: the door hands Core the owner's pid and Core verifies it on each connection,
    since the relay outlasts the other residuals;
  - the hardening deferred past default-on
    ([#973](https://github.com/lamtuanvu/pacer/issues/973)): bind a sealed call to a lane
    started from the same spawn spec, validate sealed spawn specs in the owner, warn in
    `pacer doctor` about agent sandbox settings that allow Unix sockets under `$PACER_HOME`, and
    confined executors if pacer decides to offer them.
- **The doors' own plugin calls go through Core.** A door's `plugin.doctor` ping and its
  `plugin.ui.render`, `plugin.ui.action` and settings-check calls are the private `relay`, so
  Core seals them as it seals its own calls: it answers `secrets.resolve` and `identity.sign`
  on them as above, writes their log lines, and gives each method its flag-off deadline
  (`diagnostic.ping` 5 s, which also bounds the hello, `ui.render` 2 s, `ui.action` 10 s,
  `ui.settings.validate` 2 s). The owner returns a failed call's log lines with its error, and
  when Core's deadline or a revocation ends a call that was already sent, Core shuts its write
  side and waits up to 1 s for that reply, so the lines are kept as flag-off keeps them. A call
  ended before the owner's handshake completes was never sent and fails at once. Core records
  the hello only from a successful call, so a plugin whose first call fails stays `idle` until a
  later call succeeds. The door no longer builds a sealed call of its own. A door whose Core is restarting
  refuses the operation as it does flag-off.
  Core makes each relayed call on its own owner connection and proves the owner's key there
  (item 9), as for its other calls: it refuses `relay` without an owner socket, and fails the
  call with `plugin_unavailable` before it connects when it holds no key. A door proves the
  key itself only for an attached connection's `_host.plugin.stop` frames; serve's door and an
  owning stdio connection run the owner and stop their lanes in process. No door call reaches
  a plugin any other way: the owner refuses a connection without the key and an unsealed
  `_host.plugin.call`.
- **Executors run unsandboxed, by design (#918 item 3).** Every task executor pacer launches
  (direct and Orca, headless and interactive, resume, remote, plugin executors and the owner's
  detached runs) turns off its agent CLI's own sandbox, and pacer ships no sandbox profile of
  its own. Such an executor is a same-user process: it can already read `$PACER_HOME`, the
  Keychain items and the service token, so the owner adds nothing it could not reach. The one
  sandbox pacer controls is a user-attended Codex session (`plugins/agent-session`), which runs
  with `-s workspace-write`; that sandbox denies `connect()` to the owner's socket, and a test
  pins that the launch adds no Unix-socket, network or configuration override. A user who turns
  on an agent's own sandbox for work that reaches pacer must not allow Unix sockets under
  `$PACER_HOME/run` or the per-user directory of item 5 (allowing all Unix sockets allows
  these). With such an allowance a sandboxed process can read `run/host.key` and drive the
  owner, which then starts processes outside that sandbox. Core's secrets travel on its stdin,
  so on macOS a sandbox that denies reads of the home also keeps them from a sandboxed process.
  On Linux that alone is not enough: a same-user process allowed to ptrace Core (the check that
  guards `/proc/<pid>/environ`) can open `/proc/<core>/fd/0` and race Core for the frame while
  Core starts. Core then refuses to start, so the race is visible; the sandbox must also hide
  other processes' `/proc` entries ([#973](https://github.com/lamtuanvu/pacer/issues/973)).
- **Detached stop, inspection and remote stop grants stay in Core.** Serve's supervision stops an
  orphaned direct-executor attempt with a one-use `detachedStop` grant, inspects one with
  `detachedInspect`, and stops a remote one with `remoteStop`. Core does not seal these grants
  into `call_authority`. When it issues one, it seals `capability.process.stopRun`,
  `capability.process.inspectRun` or `capability.hosts.stopOwned` as a Core method of that call,
  and answers the plugin's request on the call's bridge connection with its flag-off broker. The
  grant is therefore consumed once and bound to its task, attempt, run directory and wrapper pid
  exactly as flag-off, with the same refusal codes and texts. The owner forwards an unsealed
  request to none of them, so a plugin cannot stop or inspect a run its call was not issued.
  Core pins each host-issued SSH sequence to the owner lane that served its
  `diagnostic.ping` (`expectPid` on the sealed call, the owner's reply `pid`), so a
  flag-on remote stop, `host.check`, `host.clean`, `host.repo.setup` and remote task
  cleanup run as flag-off. Staged-input legs stay refused flag-on and run only in
  `_run` runners.
- `run/host.sock` and the plugin installation owner in [ADR 0021](0021-single-installation-owner.md)
  are different things: ADR 0021 decides which pacer installation runs the service; this
  record decides which process inside it owns plugin children.

## Rejected alternatives

- **A per-connection `flock` lease in `run/`.** The socket already shows whether an owner is
  alive and is safe to replace when stale. A lock file adds a second coordination primitive,
  and a stdio connection holding it would block serve from starting.
- **Stdio connections bind `run/host.sock`.** Serve would then have to refuse to start while a
  terminal session is open, and two stdio connections would race for the socket.
- **Every stdio connection always owns its children, beside serve.** Two owners would run the
  same plugins against the same home, which OD-2 rules out.
- **A deep home refuses flag-on stdio, or falls back to Core ownership.** Refusing loses stdio
  for every deep home once the flag is on by default. A fallback would choose the trust and
  supervision model by path length, which a programmatic client cannot see.
- **A deep home's socket in a shared `/tmp` name or under `$TMPDIR`.** Another user can create
  a shared name first, and `$TMPDIR` comes from the caller's environment.
- **Stdio leaves ownership to TypeScript when serve is live.** The stdio Core would start its
  own TypeScript children beside serve's native owner: the two-owner problem this record
  exists to avoid.
- **Sealing the detached stop and inspection grants for the owner's native process broker.**
  The grants would have crossed the socket as new `call_authority` resources, and the native
  broker would have needed a second one-use implementation with its own refusal texts. The
  grants stay in Core. A remote stop's SSH legs later run on the owner through Core's
  `expectPid` pin (B0a); they did not require sealing the grant.

## Addendum: observation generations under the owner (2026-11-13)

A policy plugin that subscribes to events gets the same events with the owner on as with the
owner off: the same filtering, payload bytes and order. With the owner on, the plugin's
subscription belongs to its lane, not to the call that made it, and lives as long as the
child.

- **Generation.** Core's `call_authority` seals `observation.generation`, the SHA-256 of the
  plugin's observation fingerprint (manifest, config and grant). The first sealed call that
  subscribes starts the lane's generation under that name. A later call sealed under another
  name stops the old child and starts a fresh one, as the registry does for a local child.
- **Source.** The owning door's Core supplies the events and task reads through the private
  kinds `observation_events`, `observation_read` and `observation_retired`. A flag-off Core
  refuses them, and so does a stdio Core attached to the service's `host.sock`. On every
  request Core checks again that the plugin is enabled, declares and is granted the
  capability, and still has the fingerprint the generation was sealed with. Core filters events
  to the subscribed types plus `reset`. `since: null` returns only the current end of the
  outbox, so a new subscription sees only later events.
- **Delivery.** The lane asks Core for new events every 100 ms. A separate task writes each
  `$/event` line within 2 s, in outbox order, with `JSON.stringify` key order and number text.
  The queue keeps the TypeScript bounds: 128 events and 256 KiB.
- **Retirement.** The generation retires when:
  - its child exits or is stopped;
  - the owner closes (serve stops or the stdio connection ends);
  - Core refuses it, for example because the plugin was disabled or reconfigured. The owner
    stops the child and records no failure.
  - a pump or delivery fails. Core logs `[observation] <reason>` and marks the plugin
    `failing`, and the owner stops the child.

  A retired generation's read owner is refused.
- **Between calls.** A request that arrives while no call is pending, or that names a read
  owner, goes to the lane's idle session. It is never answered by the next call's session.
  - The idle session answers `capability.log`, which it sends to Core with its level, and
    `capability.config.get` from the sealed hello.
  - It answers task reads and subscriptions only under the generation's read owner.
  - It refuses everything else with code `capability_denied`. Before the idle session exists,
    and for "capability token has no active pending request" and "read owner cannot authorize
    this method", the text matches the TypeScript owner. The idle session is no owning call
    (see **Owning calls** above), so once it exists a declared scoped capability is refused
    with TypeScript's "scoped capability requires an active owning call" too.

**Differences from the TypeScript owner:**

- While Core is unavailable, the lane keeps its cursor and asks again on the next tick. The
  TypeScript registry runs inside Core and has no such gap.
- Requests between calls are answered one at a time.
- Between calls, `secrets.resolve` and `identity.sign` are refused. The registry answers them
  outside a call.
- `config.get` returns the config sealed at the first call's hello, and the idle session is
  not refreshed. The registry returns the current config for every plugin. An observing child
  sees the same result because a config change moves its generation and restarts it; a child
  without a live generation keeps the stale config between calls. Calls get the current
  config, because each call seals a fresh hello.

**Rejected.** The owner reading the outbox and task store directly. That would duplicate
Core's protocol 3 event conversion and task projection, and split the authority checks
between two processes.

## Addendum: default-on (2026-12-05)

Since M3 B0b, an unset `PACER_NATIVE_PLUGIN_HOST` runs the native owner
(`serve_starts_reverse_bridge_by_default` is true). `0`, `false` or `no` on either
`PACER_NATIVE_PLUGIN_HOST` or `PACER_HOST_BRIDGE` selects the TypeScript owner (escape
hatch until B0c-8; after B0c-8 the flag is ignored with one warning line, [ADR 0035](0035-rust-plugin-registry-authority.md)
decision 6). An explicit `1` / `true` / `yes` still opts in, including on a home that
would otherwise fall back.

**Deep homes (Q2 option a).** When both flags are unset and `$PACER_HOME/run/host.sock`
exceeds 103 bytes, serve falls back to the TypeScript owner and prints `pacer: serve:
plugin host socket path exceeds 103 bytes; running the TypeScript plugin owner (set
PACER_NATIVE_PLUGIN_HOST=0 to silence, or use a shorter PACER_HOME)`. An explicit
`PACER_NATIVE_PLUGIN_HOST=1` still refuses a deep home, as item 1. Stdio connections keep
item 5 (private per-user directory, refuse when unusable).

**Residual refusals** the native owner still raises (`plugin_unavailable`), pinned by
`test/plugins-native-owner-residuals.test.ts`. Q1 keeps the classifier residual until B0c.

| Refusal text (prefix) | User-visible effect with the owner on | Deleting slice |
|---|---|---|
| `needs credential bindings, which the native process owner bridge does not carry` | classifier and keyed endpoint calls from Core are refused (Q1) | B0c |
| `needs host-side call options the native process owner bridge does not carry` | remote session streams (`onStreamProgress`), executor progress owners in serve's Core | B5 (streams), B0c |
| `needs hosts resources, which the native process owner bridge does not serve` | `pacer-remote-caller` host calls from serve's Core | B0c / C2 |
| `needs a staged command input, which the native process owner bridge does not carry` | staged SSH legs in serve's Core (none today: they run in `_run`) | B0c / C11 |
| `needs a planner borrow the native process owner bridge does not carry` | none (planner borrows are always bound) | D2 |

**Rust `plugin run` seam.** `pacer plugin run <id>` is intercepted in the Rust front door
(`crates/cli/src/plugin_run.rs`). Missing or extra arguments print `usage: pacer plugin run
<id>` and exit 2. Otherwise the front door execs `pacer-core plugin run <id>`. Until C0
(`pacer-bundled`) has a Rust entry for `<id>`, that Core path starts the TypeScript bundled
plugin. This is the one place a bundled plugin child starts.

## Addendum: registry-sealed calls (2026-12-05)

[ADR 0035](0035-rust-plugin-registry-authority.md) moves registry authority and call
sealing into the owning door. This addendum lists the private `_host.*` additions (G5)
and marks where items 3, 4 and 9 above described Core as the sealer. Those sentences
are historical until B0c-6; after B0c-6 they are superseded by this addendum.

**Registry form.** `_host.plugin.call` accepts `{id, method, params, deadlineMs?, issue,
callerMethods}` (`RegistryCall`). `issue` is `{resources?, accountHome?, plannerResources?,
credentialBindings?, expectPid?, issuer?, ttlMs?}`. `credentialBindings` are secret
references (`kind:name`); the owner resolves values itself. After B0c-6 the owner refuses
a caller-built `spawn`/`authority` with `-32602` "sealed calls are issued by the owner".
`_host.plugin.find` and `_host.plugin.stop` remain for authenticated callers.

**`_host.registry.changed`.** `{id, reset, invalidate, surface?}`. The owner applies the
change to its registry (reset crash floor, bump a surface epoch) without a Core
`changed` kind.

**`<socket>.states.json`.** The owner writes `{generation, plugins: {id: {state, error,
served, protocol, restarts, nextStartAt, pid, epoch, surfaceEpochs}}}` next to the owner
socket, atomic replace, mode 0600, only on change. Core and attached callers overlay
process fields from that file. Crash counts, readiness and pids are no longer Core-only
memory.

**Private kinds that end.** Once the owner holds registry state, Core no longer receives
`crashed`, `observation_events`, `observation_read` or `observation_retired` (nor
`spawn_spec`, `call_authority`, `ready`, `orca_bridge`). Observation delivery stays in
the owning door. The remaining private kinds on `/_internal/plugins` until B0c-8 are
the door composition kinds (`prepare`, `call`, `relay`, `stop`, `changed`, `publish`,
`log`, and S2's `snapshot`/`extension` if that slice has merged).

**Item 9 is unchanged** on who may call (owner key, HMAC handshake, stdin secrets frame)
and on `_host.plugin.find` / `_host.plugin.stop`. Only the shape of `_host.plugin.call`
and who builds the seal change.
