# Test isolation

Run `bun run test` from the checkout, optionally followed by test paths or Bun
flags. It pins the test timezone, and the preload (`test/setup.ts`) isolates
`HOME` and `PACER_HOME`, pins `PACER_PORT` to a closed loopback port, and
redirects the Ollama (`OLLAMA_HOST`) and LM Studio (`LMS_API_SERVER_INFO_PATH`)
setup probes to closed ports. So no spawned pacer process can reach the
maintainer's running service on 4317 or a local model server. Child
environments that do not inherit the preload's environment use
`test/child-env.ts` (`childEnv`, `pinnedEnv`, `closedPort`). Tests that run
their own server pass its port explicitly.

On macOS, `bun run test:sandbox` additionally runs the suite under
`sandbox-exec` (`scripts/test-sandbox.ts`), with outbound TCP to loopback
ports 4317, 11434, 1234 and 41343 and `launchctl` denied. The sandbox is
inherited by descendants, including plugin processes with sealed environments,
and it self-checks on a disposable port before starting. macOS refuses to run
its setuid `ps` inside a sandbox, so the wrapper puts a signed non-setuid copy
first on `PATH` and in `PACER_TEST_PS`. Remote-host fixtures whose login shell
resets `PATH` still reach `/bin/ps`, so some remote stop tests fail under the
sandbox on recent macOS. That's why the sandbox is opt-in, not the default.

## Running the native parity set

The `test/native-*-parity*.test.ts` files compare the Rust front door with the
TypeScript core, so they need a built binary and stay skipped without one:

1. Build it as CI does: `cargo build -p pacer --features test-ops` (the
   `test-seams` feature works too). Use a separate `CARGO_TARGET_DIR`.
2. Copy the binary to a uniquely named file and point
   `PACER_TEST_NATIVE_FRONT_DOOR` at the copy. Never rebuild or copy over a
   binary while a parity run uses it; the running tests fail with `EBADMACHO`.
3. Run each file on its own with `TZ=Asia/Ho_Chi_Minh bun test --timeout 60000
   <file>` (the `bun run test` setting is a 30 s timeout). One file per process
   keeps one slow file from hiding the others.
4. Run on a quiet machine. Many files start a core child and a service per
   case. Under a high load average they fail on timeouts instead of parity:
   `agent.detect` and assistant files, the classifier plugin (`plugin_timeout`
   in `dispatch.explain`), and `snapshot.get` ("did not become ready"). Rerun a
   failing file alone before reading it as a gap.

A red file is one of four things: an environment timeout (above), a stale
marker or forwarding expectation (the front door now answers more natively, and
scoped sessions forward by API-5), a fixture that still writes the retired
`providers:` strategy (the core migrates it, Rust refuses it by R7a; see
`docs/testing/s1-divergences.md`), or a real gap. Only the last needs a code
change.
