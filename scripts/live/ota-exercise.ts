import { prepareManualCandidate } from "./ota-candidate";
/** Fixed live managed-update scenarios. Every update write crosses the guarded public API. */
import { constants, closeSync, existsSync, fstatSync, openSync, readFileSync, realpathSync, writeFileSync, writeSync } from "node:fs";
import { join } from "node:path";
import { createHash, randomUUID } from "node:crypto";
import { HttpClient } from "../../src/api/http-client";
import type { SnapshotV3 } from "../../src/api/read-model/types";
import type { UpdateStatus } from "../../src/update/desktop/types";
import { enumerateNativeProcesses } from "../../src/update/desktop/native-os";
import { ownProcessIdentity, processIdentity, sameProcess, type ProcessIdentity } from "../../src/update/desktop/process-identity";
import { healthy, insideSandbox, loadSession, record, sourceServiceMatchesExecutable } from "./core";
import { recordOtaEvent } from "./ota-evidence";
import { assertFixtureLayoutScenario, readOtaRecord, resumeOtaStartup, updateOtaDriverRecord, type OtaOptions } from "./ota";
import { ACTIVE_WORK_SCENARIOS, MANAGED_SCENARIOS, managedExpectedPhase, newExercise, resumableStartup } from "./ota-exercise-record";
import { assertOneHandover, assertSurvivorReservation, assertSurvivorsAlive, closeSurvivorWork, leaseTreeRefusalLogged, sampleAdmission, serviceHandoverRuns, startForeignPacerInTerminal, startSurvivorWork, type AdmissionSample, type SurvivorWork } from "./ota-active-work";
import { verifyExerciseOutcome, verifyExerciseSurvivors } from "./ota-outcome";
import { fixtureRequest, retryFixtureRevision } from "./ota-request";
import { fixtureEnvironment, fixtureInstallation, inspectFixtureJobs, seedFixtureConsent, verifyFixtureBundle } from "./ota-native";
import { makeCtx } from "../../src/ctx";
import { hasReservation } from "../../src/update/desktop/admission";
import { readNativeTransaction } from "../../src/update/desktop/native-record";
import { assertRealAppUnchanged, realAppNote, snapshotRealApp } from "./ota-real-app";

export function incarnationExited(expected: ProcessIdentity): boolean {
  const current = processIdentity(expected.pid);
  if (current) return !sameProcess(current, expected);
  try { process.kill(expected.pid, 0); return false; } catch (error) { return (error as NodeJS.ErrnoException).code === "ESRCH"; }
}
export function privateFixtureBytes(path: string, limit: number): Buffer {
  if (realpathSync(path) !== path) throw Error("Fixture evidence path is not canonical");
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const info = fstatSync(fd);
    if (!info.isFile() || info.nlink !== 1 || info.uid !== process.getuid?.() || info.mode & 0o077 || info.size > limit) throw Error("Fixture evidence is not private and bounded");
    const bytes = readFileSync(fd);
    if (bytes.length > limit) throw Error("Fixture evidence exceeds limit");
    return bytes;
  } finally { closeSync(fd); }
}
export function realAppEvidencePair(root: string, resuming: boolean): { before: string; after: string } {
  const evidence = join(root, "evidence");
  if (!resuming) return { before: join(evidence, "real-app-before.json"), after: join(evidence, "real-app-after.json") };
  for (let n = 1; n < 10000; n++) {
    const before = join(evidence, `real-app-before.resume-${n}.json`), after = join(evidence, `real-app-after.resume-${n}.json`);
    if (!existsSync(before) && !existsSync(after)) return { before, after };
  }
  throw Error("No free real-app resume evidence pair");
}
export async function runManagedExercise(id: string, scenario: string, options: OtaOptions = {}): Promise<void> {
  if (!(MANAGED_SCENARIOS as readonly string[]).includes(scenario)) throw Error("UNVERIFIED: this fixed scenario has no native exercise driver");
  const session = loadSession(id, options.base), driver = ownProcessIdentity();
  let state = readOtaRecord(id, options);
  assertFixtureLayoutScenario(state, scenario);
  const resuming = resumableStartup(state.runtime, state.exercise, incarnationExited);
  if (process.platform !== "darwin" || !driver || !state.nativeFixture || state.phase !== "prepared" || (state.runtime && !resuming) || state.exercise || session.stopped || !session.serviceIdentity || (!resuming && !sameProcess(session.serviceIdentity, processIdentity(session.pid)))) throw Error("UNVERIFIED: fresh native fixture and exact source service ownership required");
  await verifyFixtureBundle(state, state.nativeFixture.baselineVersion);
  // The installed app may keep running beside the fixture; prove it is untouched at the end.
  const realApp = snapshotRealApp(enumerateNativeProcesses());
  const realAppEvidence = realAppEvidencePair(session.root, resuming);
  writeFileSync(realAppEvidence.before, JSON.stringify(realApp, null, 2) + "\n", { flag: "wx", mode: 0o600 });
  const before = await inspectFixtureJobs(state);
  if (resuming) {
    if (before.desktops.length || before.jobs[1].loaded || before.jobs[1].state !== "reserved") throw Error("Startup has unexpected native participants");
    fixtureInstallation(state, before, state.nativeFixture.baselineVersion, "managed");
    state = await resumeOtaStartup(id, state, options);
  } else {
    if (before.jobs.some(job => job.loaded || job.state !== "reserved")) throw Error("Fixture registration is already active or uncertain");
    const source = enumerateNativeProcesses().find(item => sameProcess(item.process, session.serviceIdentity!));
    if (!source || !sourceServiceMatchesExecutable(source.executable, session) || !await healthy(session)) throw Error("Source service identity or guarded ports changed");
    state = updateOtaDriverRecord(id, state, { exercise: null, runtime: { schema: 1, driver, sourceService: session.serviceIdentity, desktop: null, state: "starting", request: null } }, options);
    // Exact recorded incarnation is rechecked immediately before this one signal.
    if (!sameProcess(processIdentity(session.pid), session.serviceIdentity)) throw Error("Source service changed before handoff");
    process.kill(session.pid, "SIGTERM");
    const stopDeadline = Date.now() + 10000;
    while (!incarnationExited(session.serviceIdentity) && Date.now() < stopDeadline) await Bun.sleep(100);
    if (!incarnationExited(session.serviceIdentity)) throw Error("Source service exit unproven; fixture retained");
  }
  const log = openSync(join(session.root, resuming ? `evidence/native-desktop-retry-${driver.pid}.log` : "evidence/native-desktop.log"), constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o600);
  let launched: ProcessIdentity | null;
  try {
    seedFixtureConsent(state);
    const desktop = Bun.spawn([join(state.currentApp, "Contents/MacOS/pacer")], { env: fixtureEnvironment(state), stdin: "ignore", stdout: log, stderr: log });
    launched = processIdentity(desktop.pid);
  } finally { closeSync(log); }
  if (!launched) throw Error("Launched desktop incarnation unavailable; fixture retained");
  state = updateOtaDriverRecord(id, state, { exercise: null, runtime: { ...state.runtime!, desktop: launched } }, options);
  const token = privateFixtureBytes(join(state.pacerHome, "token"), 4096).toString("utf8").trim();
  const client = new HttpClient(`http://127.0.0.1:${session.port}`, token, { protocol: 3, timeoutMs: 30000 });
  let unsubscribe = () => {};
  const activeWork = (ACTIVE_WORK_SCENARIOS as readonly string[]).includes(scenario);
  let work: SurvivorWork | null = null, foreign: Awaited<ReturnType<typeof startForeignPacerInTerminal>> | null = null;
  const admissionSamples: AdmissionSample[] = [];
  let admissionTrace: ReturnType<typeof setInterval> | undefined;
  let journalTrace: ReturnType<typeof setInterval> | undefined;
  let journalTraceFd: number | undefined;
  try {
    let installationId: string | undefined;
    let lastBaselineObservation = "No native baseline observed";
    const readyDeadline = Date.now() + 60000;
    while (Date.now() < readyDeadline) {
      try {
        const jobs = await inspectFixtureJobs(readOtaRecord(id, options));
        const installation = fixtureInstallation(state, jobs, state.nativeFixture!.baselineVersion, "managed");
        const snapshot = await client.snapshot();
        const status = (snapshot.snapshot as unknown as SnapshotV3).desktopUpdates?.find(item => item.installationId === installation.id);
        lastBaselineObservation = status
          ? `phase=${status.phase}, ownership=${status.ownership}, version=${status.current}, actions=${status.actions.join(",")}`
          : "Verified native installation is missing from the service snapshot";
        if (status?.ownership === "managed" && status.current === state.nativeFixture!.baselineVersion && status.actions.includes("check")) { installationId = installation.id; break; }
      } catch (error) {
        // Retain bounded diagnostic evidence; observation failure grants no work.
        lastBaselineObservation = error instanceof Error ? error.message.slice(0, 1024) : "Native baseline observation failed";
      }
      await Bun.sleep(250);
    }
    if (!installationId) throw Error(`Native managed baseline did not become provable: ${lastBaselineObservation}`);
    const preserved = ["strategy.yaml", "token"].map(name => ({ name, sha256: createHash("sha256").update(privateFixtureBytes(join(state.pacerHome, name), 1048576)).digest("hex") }));
    state = readOtaRecord(id, options);
    state = updateOtaDriverRecord(id, state, { runtime: { ...state.runtime!, state: "managed" }, exercise: { ...newExercise(scenario, driver, installationId), state: "running" } }, options);
    const initial = await client.snapshot();
    unsubscribe = client.subscribe(initial.seq, event => {
      recordOtaEvent(session, scenario, event);
    });
    async function status(): Promise<UpdateStatus> { return client.call("desktop.update.status", { installationId }); }
    async function mutate(action: "check" | "download" | "restart" | "configure", extra: Record<string, unknown> = {}): Promise<void> {
      const clearRequest = () => {
        const latest = readOtaRecord(id, options);
        updateOtaDriverRecord(id, latest, { exercise: latest.exercise, runtime: { ...latest.runtime!, request: null } }, options);
      };
      await retryFixtureRevision(async () => {
        const current = await status(), params = { installationId, requestId: `fixture-${randomUUID()}`, expectRevision: current.revision, ...extra }, op = `desktop.update.${action}`;
        let latest = readOtaRecord(id, options);
        latest = updateOtaDriverRecord(id, latest, { exercise: latest.exercise, runtime: { ...latest.runtime!, request: fixtureRequest(op, params) } }, options);
        await client.call(op, params); // A lost response leaves exact request evidence intact.
        clearRequest();
      }, clearRequest, action === "restart" ? async () => { await waitStatus(value => value.actions.includes("restart"), 60000); } : undefined);
    }
    async function waitStatus(predicate: (status: UpdateStatus) => boolean, timeout: number): Promise<UpdateStatus> {
      const end = Date.now() + timeout; let last: UpdateStatus | undefined;
      while (Date.now() < end) {
        try { last = await status(); } catch { /* service handoff may temporarily interrupt loopback */ }
        if (last && predicate(last)) return last;
        if (last?.phase === "error") throw Error(`Fixture operation failed: ${last.error?.message ?? last.phase}`);
        await Bun.sleep(250);
      }
      throw Error(`Fixture outcome not established (${last?.phase ?? "unavailable"})`);
    }
    for (let attempt = 0; ; attempt++) {
      try {
        // This scenario proves the explicit check/download/restart path from
        // the immutable bridge. Default automatic behavior is reported separately.
        await prepareManualCandidate({ mutate, waitStatus });
        break;
      } catch (error) {
        // A check or download can fail before any transaction exists, for example when the
        // desktop reconnects mid-operation; the error hint tells a person to retry. Anything
        // else, or a third failure, fails the scenario.
        const current = await status().catch(() => undefined);
        if (attempt >= 2 || !current || current.phase !== "error" || current.transactionId !== null) throw error;
        record(session, { kind: "note", behavior: `OTA ${scenario} candidate retry`, surface: "public API", verdict: "UNVERIFIED", text: `Retrying the pre-transaction check after: ${current.error?.message ?? "error"}` });
      }
    }
    journalTraceFd = openSync(join(session.root, "evidence/native-journal-trace.jsonl"), constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o600);
    let lastJournalRevision = -1, traceBytes = 0;
    journalTrace = setInterval(() => {
      try {
        const current = readOtaRecord(id, options), tx = current.exercise?.transactionId;
        if (!tx || journalTraceFd === undefined || traceBytes >= 1048576) return;
        const value = JSON.parse(privateFixtureBytes(join(current.pacerHome, "desktop-updates/native", installationId!, tx, "journal.json"), 1048576).toString("utf8"));
        if (value.revision === lastJournalRevision) return;
        const last = value.steps.at(-1);
        const line = JSON.stringify({ at: new Date().toISOString(), revision: value.revision, state: value.state, error: value.error, lastAction: last?.action, completed: last?.evidence !== null }) + "\n";
        writeSync(journalTraceFd, line); traceBytes += Buffer.byteLength(line); lastJournalRevision = value.revision;
      } catch { /* Observation never authorizes a native effect or changes its result. */ }
    }, 100);
    if (activeWork) {
      // Running work the update must keep: terminal session hosts mark their own leases survivors.
      work = await startSurvivorWork(client, state.pacerHome);
      if (scenario === "active-work-foreign") foreign = await startForeignPacerInTerminal(join(session.root, "evidence"), `http://127.0.0.1:${session.port}`, token, work);
      admissionTrace = setInterval(() => {
        try { const sample = sampleAdmission(state.pacerHome); if (sample && admissionSamples.length < 20000) admissionSamples.push(sample); }
        catch { /* Observation only. */ }
      }, 100);
    }
    // Opt-in hold for a person or agent to start work under the old service before the install
    // (live validation of ADR 0034, S8): writes <file>, waits up to 15 minutes for <file>.go.
    const holdSetting = process.env.PACER_LIVE_OTA_HOLD_BEFORE_RESTART;
    if (holdSetting) {
      const hold = insideSandbox(holdSetting, session.root, "PACER_LIVE_OTA_HOLD_BEFORE_RESTART");
      writeFileSync(hold, `${new Date().toISOString()} candidate downloaded; waiting for ${hold}.go\n`, { mode: 0o600, flag: "wx" });
      const holdEnd = Date.now() + 15 * 60_000;
      while (!existsSync(`${hold}.go`) && Date.now() < holdEnd) await Bun.sleep(1000);
      record(session, { kind: "note", behavior: `OTA ${scenario}`, surface: "harness", text: `Held before restart until ${existsSync(`${hold}.go`) ? "released" : "the 15-minute limit"}` });
    }
    await mutate("restart", { version: "0.2.4" });
    const expectedPhase = managedExpectedPhase(scenario);
    if (expectedPhase === null) {
      // A foreign pacer under a survivor terminal must stop the install after survivors were
      // admitted: the reservation held only survivors, the service's coverage refused the foreign
      // process before any authorization, and nothing was swapped or rolled back.
      const refused = await waitStatus(value => value.phase === "error" || ["installing", "verifying", "complete", "restored", "rolling-back", "recovery-failed"].includes(value.phase), 180000).catch(() => undefined);
      const latest = refused ?? await status();
      if (latest.phase !== "error" || latest.error?.code !== "pre_handoff") throw Error(`Expected a pre-handoff refusal, observed ${latest.phase}${latest.error ? ` (${latest.error.code})` : ""}`);
      // The fixture binds the exercise transaction only at authorization, which must not happen here;
      // the refused update keeps its transaction ID in the public status.
      const tx = latest.transactionId;
      if (!tx) throw Error("No transaction was prepared, so survivors were never admitted");
      assertSurvivorReservation(admissionSamples, tx);
      // The refusing layer must be the service's coverage, for a pacer inside a survivor's lease tree
      // (not the older out-of-tree foreign-path rule, and not a later helper refusal).
      const refusal = leaseTreeRefusalLogged(state.pacerHome, work!.logOffset);
      if (!refusal) throw Error("The service did not refuse a foreign pacer inside a survivor's lease tree");
      const ctx = makeCtx({ home: state.pacerHome, pacerHome: state.pacerHome, env: fixtureEnvironment(state) });
      const native = (() => { try { return readNativeTransaction(ctx, installationId!, tx); } catch { return null; } })();
      if (native?.authorization) throw Error("An install was authorized despite the foreign pacer process");
      await verifyFixtureBundle(readOtaRecord(id, options), "0.2.3");
      assertSurvivorsAlive(state.pacerHome, work!);
      if (serviceHandoverRuns(state.pacerHome, work!.logOffset).runs.length) throw Error("A refused update handed over running work");
      foreign?.stop(); foreign = null;
      clearInterval(admissionTrace); admissionTrace = undefined;
      writeFileSync(join(session.root, "evidence/active-work-admission.json"), JSON.stringify(admissionSamples.slice(-2000), null, 2) + "\n", { flag: "wx", mode: 0o600 });
      record(session, { kind: "note", behavior: `OTA ${scenario}`, surface: "desktop / public API / native coverage", verdict: "PASS", text: `Survivors were admitted (reservation ${tx} with survivors: true), then a foreign pacer started inside a survivor terminal was refused by the service coverage layer (lease-tree rule: foreign=${refusal.foreign}, lease-tree=${refusal.leaseTree}) before authorization (${latest.error?.message ?? "pre_handoff"}). No native authorization, the fixture stayed on 0.2.3, ${work!.terminals.length} terminal hosts kept running and nothing was handed over.` });
      state = readOtaRecord(id, options);
      updateOtaDriverRecord(id, state, { runtime: { ...state.runtime!, request: null }, exercise: { ...state.exercise!, state: "complete" } }, options);
      return;
    }
    const expected = expectedPhase;
    let outcome: UpdateStatus | undefined;
    if (scenario === "restore-failure") {
      // This fault deliberately prevents the service from being relaunched.
      // Require the authorized offline journal, both consumed faults, retained
      // admission and native participant absence; never invent an API response.
      const ctx = makeCtx({ home: state.pacerHome, pacerHome: state.pacerHome, env: fixtureEnvironment(state) });
      const deadline = Date.now() + 360000;
      let observed = false;
      while (Date.now() < deadline) {
        try {
          const latest = readOtaRecord(id, options), tx = latest.exercise?.transactionId;
          if (tx && latest.exercise!.faults.every(fault => fault.consumed !== null)) {
            const native = readNativeTransaction(ctx, installationId!, tx);
            if (native.authorization && native.journal.state === "recovery-failed" && hasReservation(ctx, tx)) {
              const jobs = await inspectFixtureJobs(latest);
              if (!jobs.desktops.length && !jobs.jobs[0].loaded && !jobs.jobs[0].process) { observed = true; break; }
            }
          }
        } catch { /* Incomplete or busy native observations grant no success. */ }
        await Bun.sleep(250);
      }
      if (!observed) throw Error("Expected offline restoration failure was not established");
    } else {
      // A candidate on ADR 0034 reports the older updater's finished install as idle, so idle counts
      // only once the exercise transaction's native journal is committed.
      const committed = (): boolean => {
        try {
          const tx = readOtaRecord(id, options).exercise?.transactionId; if (!tx) return false;
          const journal = privateFixtureBytes(join(state.pacerHome, "desktop-updates/native", installationId!, tx, "journal.json"), 1048576);
          return JSON.parse(journal.toString("utf8")).state === "committed";
        } catch { return false; }
      };
      outcome = await waitStatus(value => value.phase === expected || (expected === "complete" && value.phase === "idle" && committed()), 360000);
    }
    state = readOtaRecord(id, options);
    const tx = state.exercise?.transactionId;
    if (!tx || !state.exercise!.faults.every(fault => fault.consumed !== null)) throw Error("Native checkpoint evidence is incomplete");
    const directory = join(state.pacerHome, "desktop-updates/native", installationId, tx);
    const journal = JSON.parse(privateFixtureBytes(join(directory, "journal.json"), 1048576).toString("utf8"));
    const prepared = privateFixtureBytes(join(directory, "prepared.json"), 1048576);
    const expectedJournal = expected === "complete" ? "committed" : expected;
    verifyExerciseOutcome(scenario, installationId, tx, outcome?.phase, prepared, journal);
    for (const file of preserved) {
      const actual = createHash("sha256").update(privateFixtureBytes(join(state.pacerHome, file.name), 1048576)).digest("hex");
      if (actual !== file.sha256) throw Error(`Fixture user data changed during update: ${file.name}`);
    }
    if (expected !== "recovery-failed") {
      const version = expected === "complete" ? "0.2.4" : "0.2.3";
      await verifyFixtureBundle(state, version);
      const retirementDeadline = Date.now() + 30000;
      let survived = false;
      while (Date.now() < retirementDeadline) {
        try {
          const terminal = JSON.parse(privateFixtureBytes(join(directory, "journal.json"), 1048576).toString("utf8"));
          if (!terminal.steps.some((step: any) => step.action.kind === "retire-recovery" && step.evidence?.kind === "complete")) { await Bun.sleep(250); continue; }
          verifyExerciseOutcome(scenario, installationId, tx, outcome?.phase, prepared, terminal);
          const jobs = await inspectFixtureJobs(readOtaRecord(id, options));
          verifyExerciseSurvivors(terminal, jobs, state.serviceLabel, state.recoveryLabel);
          if (outcome?.current !== version || fixtureInstallation(state, jobs, version, "managed").id !== installationId) throw Error("Final managed installation differs from verified outcome");
          survived = true; break;
        } catch { /* Cleanup may still hold the native lock; never turn missing participants into success. */ }
        await Bun.sleep(250);
      }
      if (!survived) throw Error("Final desktop/service survival after native retirement was not established");
    }
    if (activeWork && work) {
      clearInterval(admissionTrace); admissionTrace = undefined;
      writeFileSync(join(session.root, "evidence/active-work-admission.json"), JSON.stringify(admissionSamples.slice(-2000), null, 2) + "\n", { flag: "wx", mode: 0o600 });
      assertSurvivorReservation(admissionSamples, tx);
      assertSurvivorsAlive(state.pacerHome, work);
      // Exactly one handover on commit; none when the update rolled back.
      // The commit signal and the desktop's step-0 call together make one handover; a rollback makes none.
      // The new desktop may call step 0 a little after the commit; give it time to land.
      await Bun.sleep(expected === "complete" ? 15000 : 5000);
      const runs = serviceHandoverRuns(state.pacerHome, work.logOffset);
      const commit = assertOneHandover(runs, expected === "complete", work.terminals.length);
      const lines = commit ? [`commit run: signalled=${commit.signalled}; ${commit.summary}`, ...runs.runs.filter(run => run.origin === "request").map(run => `step-0 request run: signalled=${run.signalled}`)] : [];
      const wanted = commit ? 1 : 0;
      record(session, { kind: "note", behavior: `OTA ${scenario} running work`, surface: "native admission / service log", verdict: "PASS", text: `${work.terminals.length} terminal hosts survived as the same incarnations; the reservation admitted survivor leases; ${wanted ? `one handover in total: ${lines.join(" | ").slice(0, 600)}` : "no handover run after rollback"}. Headless runner and executor-session survivors are not exercised by this driver.` });
    }
    const realAppAfter = snapshotRealApp(enumerateNativeProcesses());
    writeFileSync(realAppEvidence.after, JSON.stringify(realAppAfter, null, 2) + "\n", { flag: "wx", mode: 0o600 });
    assertRealAppUnchanged(realApp, realAppAfter);
    record(session, { kind: "note", behavior: `OTA ${scenario} installed app untouched`, surface: "native desktop", verdict: realApp.processes.length && !realAppAfter.processes.length ? "UNVERIFIED" : "PASS", text: realAppNote(realApp, realAppAfter) });
    state = readOtaRecord(id, options);
    updateOtaDriverRecord(id, state, { runtime: { ...state.runtime!, request: null }, exercise: { ...state.exercise!, state: expected === "recovery-failed" ? "failed" : "complete" } }, options);
    record(session, { kind: "note", behavior: `OTA ${scenario}`, surface: "desktop / public API / native journal", verdict: "PASS", text: `Observed ${expectedJournal}${outcome ? " with matching public status" : " offline, with both faults consumed, admission retained and desktop/service absent"}; exact native checkpoint and journal evidence verified. Configuration and authentication token remained byte-identical. Owned native processes and registrations retained until verified retirement.` });
  } catch (error) {
    record(session, { kind: "note", behavior: `OTA ${scenario}`, surface: "desktop / public API / native journal", verdict: "FAIL", text: error instanceof Error ? error.message : "Native exercise failed; resources and evidence retained." });
    throw error;
  } finally {
    clearInterval(journalTrace);
    clearInterval(admissionTrace);
    try { foreign?.stop(); } catch { /* The foreign process is ours; a failed stop is reported by the next run. */ }
    if (activeWork) await closeSurvivorWork(client, work).catch(() => {});
    try { if (journalTraceFd !== undefined) closeSync(journalTraceFd); }
    finally { try { unsubscribe(); } finally { client.close(); } }
    if (!existsSync(realAppEvidence.after)) try {
      writeFileSync(realAppEvidence.after, JSON.stringify(snapshotRealApp(enumerateNativeProcesses()), null, 2) + "\n", { flag: "wx", mode: 0o600 });
    } catch (error) {
      try { record(session, { kind: "note", behavior: `OTA ${scenario} installed app after-snapshot`, surface: "native desktop", verdict: "UNVERIFIED", text: error instanceof Error ? error.message : "Real-app after-snapshot failed" }); }
      catch { /* Keep the exercise's original error when even the note cannot be written. */ }
    }
  }
}
