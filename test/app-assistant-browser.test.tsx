import { expect, test } from "bun:test";
import { chromium, webkit, type Page } from "playwright-core";
import { generateTokensCss, readTokens } from "../app/tokens-gen";

// Run with PACER_TEST_BROWSER pointing to a local Chromium/Chrome executable; without it these checks skip.
const browserPath = process.env.PACER_TEST_BROWSER;
const browserTest = test.skipIf(!browserPath);
// The desktop app is a WebKit window. Run with PACER_TEST_WEBKIT=1 after `bunx playwright-core install webkit`.
const webkitTest = test.skipIf(!process.env.PACER_TEST_WEBKIT);

/** `hostFails`: the assistant's lazy chunk cannot be fetched while the page's `hostFails` is true, as after an update. */
async function build({ hostFails = false } = {}) {
  const result = await Bun.build({ entrypoints: ["test/fixtures/app-assistant-browser.tsx"], target: "browser", splitting: false, plugins: hostFails ? [{ name: "host-fails", setup(b) {
    b.onLoad({ filter: /shell\/(Layout|assistant-entry)\.tsx?$/ }, async ({ path }) => ({ loader: "tsx", contents: (await Bun.file(path).text()).replace(/import\("(\.\/assistant\/AssistantHost)"\)(?=\.then)/, '((window as any).hostFails ? Promise.reject(new Error("gone")) : import("$1"))') }));
  } }] : [] });
  expect(result.success).toBe(true);
  const css = [generateTokensCss(readTokens("app/src/ds")), ...await Promise.all(["app/src/ds/components.css", "app/src/ds/feedback.css", "app/src/styles.css", "app/src/shell/assistant/assistant.css"].map(path => Bun.file(path).text()))].join("\n");
  return { source: await result.outputs[0]!.text(), css };
}
async function open(page: Page, built: { source: string; css: string }, search = "") {
  await page.route("http://pacer.test/**", route => route.fulfill({ contentType: "text/html", body: '<!doctype html><title>assistant</title><div id="app"></div>' }));
  await page.goto(`http://pacer.test/${search}#/dispatch`);
  await page.evaluate(css => { document.head.insertAdjacentHTML("beforeend", `<style>${css}</style>`); }, built.css);
  await page.evaluate(async code => { const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" })); await import(url); URL.revokeObjectURL(url); }, built.source);
  await page.locator("#main-content").waitFor();
}
const focused = (page: Page, selector: string) => page.waitForFunction(at => document.activeElement?.matches(at), selector, { timeout: 2000 });
/** The sheet loads lazily after first paint: wait for its launcher before using the shortcut. */
async function openSheet(page: Page) {
  await page.getByRole("button", { name: "Open assistant" }).waitFor();
  await page.keyboard.press("Meta+j");
  await focused(page, 'input[aria-label="Ask pacer"]');
}
const animating = (page: Page) => page.evaluate(() => [...document.querySelectorAll(".pc-aurora__glow span")].map(el => getComputedStyle(el).animationName));

browserTest("assistant_opens_with_meta_j_focuses_input_and_escape_returns_focus", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    const launcher = page.getByRole("button", { name: "Open assistant" });
    await launcher.waitFor();
    await expect(launcher.getAttribute("aria-expanded")).resolves.toBe("false");
    // The sheet stays mounted but inert and hidden while closed.
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
    await launcher.focus();
    await page.keyboard.press("Meta+j");
    await focused(page, 'input[aria-label="Ask pacer"]');
    // The launcher hides while open; the sheet carries its own close button.
    expect(await page.locator(".pc-aurora-launcher").count()).toBe(0);
    await expect(page.getByRole("button", { name: "Close assistant" }).isVisible()).resolves.toBe(true);
    await expect(page.getByRole("region", { name: "Assistant" }).isVisible()).resolves.toBe(true);
    await page.keyboard.press("Escape");
    await focused(page, '[aria-label="Open assistant"]');
    expect(await page.evaluate(() => (window as any).pageEscapes)).toBe(0);
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
    // Ctrl-J toggles through the shortcut registry; Meta-J again closes.
    await page.keyboard.press("Control+j");
    await focused(page, 'input[aria-label="Ask pacer"]');
    await page.keyboard.press("Meta+j");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
  } finally { await browser.close(); }
}, 20_000);

browserTest("assistant_announces_only_the_finished_answer_in_a_polite_log", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    const log = page.getByRole("log", { name: "Conversation" });
    await expect(log.getAttribute("aria-live")).resolves.toBe("polite");
    await page.getByRole("button", { name: "What needs me today?" }).click();
    // While generating, the streamed text is hidden from assistive technology.
    await page.getByText("partial text that must not be announced").waitFor();
    expect(await page.evaluate(() => !!document.querySelector('.pc-aurora__log [aria-hidden="true"] .pc-prose'))).toBe(true);
    await log.getByText("Three tasks need you.").waitFor();
    expect(await page.evaluate(() => document.querySelector(".pc-aurora__log")!.textContent!.includes("must not be announced"))).toBe(false);
    // The finished answer links to the task it came from.
    await expect(log.getByRole("link", { name: "t-20261028-101010-ab12" }).getAttribute("href")).resolves.toBe("#/tasks/t-20261028-101010-ab12");
    await expect(page.evaluate(() => (window as any).asked[0].scope)).resolves.toEqual({ kind: "dispatch", days: 7 });
  } finally { await browser.close(); }
}, 20_000);

browserTest("assistant_aurora_has_board_ambient_motion_and_never_moves_under_reduced_motion", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const reducedMotion of ["no-preference", "reduce"] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion });
      await open(page, built);
      await openSheet(page);
      // The adopted Shell board has ambient motion even before a question.
      expect((await animating(page)).every(name => reducedMotion === "reduce" ? name === "none" : name !== "none")).toBe(true);
      await page.keyboard.type("how is the budget");
      await page.keyboard.press("Enter");
      await page.getByText("Thinking…").first().waitFor();
      const names = await animating(page);
      if (reducedMotion === "reduce") expect(names.every(name => name === "none")).toBe(true);
      else expect(names.every(name => name !== "none")).toBe(true);
      // Under reduced motion the sheet's own open and close are instant.
      if (reducedMotion === "reduce") expect(await page.locator(".pc-aurora").evaluate(el => getComputedStyle(el).transitionDuration)).toBe("0s");
      await transcript(page).getByText("Three tasks need you.").waitFor();
      expect((await animating(page)).every(name => reducedMotion === "reduce" ? name === "none" : name !== "none")).toBe(true);
      await page.close();
    }
  } finally { await browser.close(); }
}, 30_000);

/** What the running turn shows: the working indicator's motion, and the streaming answer's text and caret. */
const runningState = (page: Page) => page.evaluate(() => {
  const turns = document.querySelectorAll(".pc-aurora__log .pc-assistant-turn");
  const turn = turns[turns.length - 1];
  const spinner = turn?.querySelector(".pc-aurora-thinking__spinner");
  const answer = turn?.querySelector(".pc-assistant-answer");
  const blocks = answer?.querySelectorAll(".pc-prose > *");
  const last = blocks?.[blocks.length - 1];
  const caret = last ? getComputedStyle(last, "::after") : null;
  return {
    thinking: !!turn?.querySelector(".pc-aurora-thinking"),
    spinner: spinner ? { shown: getComputedStyle(spinner).display !== "none", animation: getComputedStyle(spinner).animationName } : null,
    spark: !!turn?.querySelector(".pc-aurora-thinking svg") && getComputedStyle(turn!.querySelector(".pc-aurora-thinking svg")!).display !== "none",
    text: answer?.textContent ?? "",
    caret: caret && caret.content !== "none" && caret.content !== "normal" ? caret.animationName : null,
  };
});

browserTest("assistant_running_turn_moves_while_it_thinks_and_the_answer_grows_as_it_streams", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const motion of ["no-preference", "reduce", "still"] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion: motion === "reduce" ? "reduce" : "no-preference" });
      if (motion === "still") await page.addInitScript(() => localStorage.setItem("pacer.assistant.preferences", JSON.stringify({ stillAurora: true })));
      await open(page, built, "?stream");
      await openSheet(page);
      await ask(page, "what needs me");
      await page.locator(".pc-aurora__log .pc-aurora-thinking").waitFor();
      const thinking = await runningState(page);
      expect(thinking.spinner?.shown).toBe(motion === "no-preference");
      // The board's spinner turns while the turn thinks; reduced motion and Still aurora keep the still spark instead.
      if (motion === "no-preference") expect(thinking.spinner!.animation).toBe("pc-icon-spin");
      else expect(thinking.spark).toBe(true);
      // The answer grows while it streams, a few words at a time, with a caret at its end.
      const seen: string[] = [];
      const carets = new Set<string | null>();
      for (let i = 0; i < 60 && !seen.at(-1)?.includes("word 8"); i++) {
        const now = await runningState(page);
        if (now.text && now.text !== seen.at(-1)) { seen.push(now.text); carets.add(now.caret); }
        await page.waitForTimeout(60);
      }
      expect(seen.length).toBeGreaterThanOrEqual(4);
      for (let i = 1; i < seen.length; i++) expect(seen[i]!.startsWith(seen[i - 1]!.trim().slice(0, 6))).toBe(true);
      expect(seen.at(-1)).toContain("word 8");
      expect([...carets]).toEqual([motion === "no-preference" ? "pc-assistant-caret" : "none"]);
      // Once the answer ends, nothing is shown as still writing.
      await page.waitForFunction(() => !document.querySelector(".pc-aurora__log .pc-assistant-answer[data-streaming=true]"));
      expect((await runningState(page)).caret).toBeNull();
      await page.close();
    }
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_answer_sent_in_one_burst_is_shown_as_it_was_written_unless_motion_is_reduced", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const motion of ["no-preference", "reduce", "still"] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion: motion === "reduce" ? "reduce" : "no-preference" });
      if (motion === "still") await page.addInitScript(() => localStorage.setItem("pacer.assistant.preferences", JSON.stringify({ stillAurora: true })));
      await open(page, built, "?burst");
      await openSheet(page);
      await ask(page, "what needs me");
      await page.locator(".pc-aurora__log .pc-aurora-thinking").waitFor();
      // Sample every animation frame until the whole answer shows.
      const lengths: number[] = await page.evaluate(() => new Promise(resolve => {
        const seen: number[] = [];
        const tick = () => {
          const turns = document.querySelectorAll(".pc-aurora__log .pc-assistant-turn");
          const answer = turns[turns.length - 1]?.querySelector(".pc-assistant-answer");
          const text = answer?.textContent ?? "";
          if (text.startsWith("Sentence 1 ") && text.length !== seen.at(-1)) seen.push(text.length);
          if (seen.length && answer?.getAttribute("data-streaming") !== "true") resolve(seen); else requestAnimationFrame(tick);
        };
        tick();
      }));
      const full = lengths.at(-1)!;
      expect(full).toBeGreaterThan(600);
      if (motion === "no-preference") {
        // It grows over several frames, never shrinks, and ends whole.
        expect(lengths.length).toBeGreaterThanOrEqual(4);
        expect(lengths[0]!).toBeLessThan(full / 2);
        for (let i = 1; i < lengths.length; i++) expect(lengths[i]!).toBeGreaterThan(lengths[i - 1]!);
      } else expect(lengths).toEqual([full]);
      await page.waitForFunction(() => !document.querySelector(".pc-aurora__log .pc-assistant-answer[data-streaming=true]"));
      await page.close();
    }
  } finally { await browser.close(); }
}, 40_000);

/** Answer lengths on every animation frame of the newest turn in `scope`, until nothing in it is still being written. */
const revealLengths = (page: Page, scope = ".pc-aurora__log", onFrame?: string) => page.evaluate(([at, run]) => new Promise<{ t: number; n: number }[]>(resolve => {
  const seen: { t: number; n: number }[] = [];
  const t0 = performance.now();
  const tick = () => {
    if (run && seen.length === 3) (window as any)[run]?.();
    const turns = document.querySelectorAll(`${at} .pc-assistant-turn`);
    const answer = turns[turns.length - 1]?.querySelector(".pc-assistant-answer");
    const n = answer?.textContent?.length ?? 0;
    if (n && n !== seen.at(-1)?.n) seen.push({ t: performance.now() - t0, n });
    if (seen.length && answer?.getAttribute("data-streaming") !== "true") resolve(seen); else requestAnimationFrame(tick);
  };
  tick();
}), [scope, onFrame ?? ""] as const);

browserTest("assistant_reveal_takes_about_a_second_whatever_the_burst", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?flood");
    await openSheet(page);
    await ask(page, "what needs me");
    const seen = await revealLengths(page);
    expect(seen.at(-1)!.n).toBeGreaterThan(5000);
    expect(seen.length).toBeGreaterThanOrEqual(4);
    // About a second from the first words to the last, even for 5,000 characters.
    expect(seen.at(-1)!.t - seen[0]!.t).toBeLessThan(1300);
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_still_aurora_turned_on_during_a_reveal_shows_the_rest_at_once", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const still = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(still, built, "?flood");
    await still.evaluate(() => { (window as any).stillNow = () => { localStorage.setItem("pacer.assistant.preferences", JSON.stringify({ stillAurora: true })); window.dispatchEvent(new StorageEvent("storage", { key: "pacer.assistant.preferences" })); }; });
    await openSheet(still);
    await ask(still, "what needs me");
    const stopped = await revealLengths(still, ".pc-aurora__log", "stillNow");
    expect(stopped.length).toBeLessThanOrEqual(6);
    expect(stopped.at(-1)!.t - stopped[2]!.t).toBeLessThan(200);
    await still.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_answer_moved_to_the_full_view_mid_answer_keeps_what_was_already_shown", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?stream");
    await openSheet(page);
    await ask(page, "what needs me");
    await page.waitForFunction(() => (document.querySelector(".pc-aurora__log .pc-assistant-answer")?.textContent?.length ?? 0) > 20);
    // Expand to the full view and read its answer on the very first frame the full view is drawn.
    const [before, first] = await page.evaluate(() => new Promise<[number, number]>((resolve, reject) => {
      const before = document.querySelector(".pc-aurora__log .pc-assistant-answer")?.textContent?.length ?? 0;
      const expand = document.querySelector<HTMLElement>('button[aria-label="Expand assistant"]');
      if (!expand) { reject(new Error("no Expand control")); return; }
      expand.click();
      const tick = () => {
        const answer = document.querySelector(".pc-aurora--max .pc-assistant-answer");
        if (answer) resolve([before, answer.textContent?.length ?? 0]); else requestAnimationFrame(tick);
      };
      tick();
    }));
    expect(before).toBeGreaterThan(20);
    expect(first).toBeGreaterThanOrEqual(before);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_answer_ending_in_a_list_shows_the_caret_and_still_aurora_stills_it", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const still of [false, true]) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      if (still) await page.addInitScript(() => localStorage.setItem("pacer.assistant.preferences", JSON.stringify({ stillAurora: true })));
      await open(page, built, "?stream&list");
      await openSheet(page);
      await ask(page, "what needs me");
      await page.waitForFunction(() => !!document.querySelector(".pc-aurora__log .pc-assistant-answer[data-streaming=true] .pc-prose > ul:last-child li"));
      const caret = await page.evaluate(() => {
        const items = document.querySelectorAll(".pc-aurora__log .pc-assistant-answer[data-streaming=true] .pc-prose > ul:last-child > li");
        const after = getComputedStyle(items[items.length - 1]!, "::after");
        return { drawn: after.content !== "none" && after.content !== "normal", animation: after.animationName };
      });
      expect(caret).toEqual({ drawn: true, animation: still ? "none" : "pc-assistant-caret" });
      await page.close();
    }
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_answer_after_a_reset_is_revealed_from_its_start", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?reset");
    await openSheet(page);
    await ask(page, "what needs me");
    // The failed run's fragment is shown in full first.
    await page.waitForFunction(() => (document.querySelector(".pc-aurora__log .pc-assistant-answer")?.textContent ?? "").startsWith("A fragment") && document.querySelector(".pc-aurora__log .pc-assistant-answer")?.getAttribute("data-streaming") === "true");
    await page.waitForFunction(() => (document.querySelector(".pc-aurora__log .pc-assistant-answer")?.textContent?.length ?? 0) > 300);
    // Then the retried answer: the reveal starts again from its start, not from where the fragment had got to.
    const lengths: number[] = await page.evaluate(() => new Promise(resolve => {
      const seen: number[] = [];
      const tick = () => {
        const text = document.querySelector(".pc-aurora__log .pc-assistant-answer")?.textContent ?? "";
        if (text.startsWith("Sentence 1 ") && text.length !== seen.at(-1)) seen.push(text.length);
        if (seen.length && document.querySelector(".pc-aurora__log .pc-assistant-answer")?.getAttribute("data-streaming") !== "true") resolve(seen); else requestAnimationFrame(tick);
      };
      tick();
    }));
    expect(lengths[0]!).toBeLessThan(150);
    expect(lengths.at(-1)!).toBeGreaterThan(600);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_card_is_the_only_primary_control_and_runs_only_after_a_click", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    await page.keyboard.type("please retry the failed task");
    await page.keyboard.press("Enter");
    const retry = page.getByRole("button", { name: "Retry", exact: true });
    await retry.waitFor();
    expect(await page.evaluate(() => (window as any).recorded.length)).toBe(0);
    // The assistant's words are labelled, and the host's summary is not the model's text.
    await page.getByText("The assistant's note").waitFor();
    expect(await page.locator(".pc-aurora .pc-btn--primary").count()).toBe(1);
    await retry.click();
    await transcript(page).getByText("Done.").waitFor();
    const recorded = await page.evaluate(() => (window as any).recorded);
    expect(recorded[0].op).toBe("dispatch.retry");
    expect(recorded[0].params).toMatchObject({ id: "t-20261028-101010-ab12", expect_rev: 3 });
    expect(typeof recorded[0].params.requestId).toBe("string");
    expect(recorded.at(-1)).toMatchObject({ cardId: "card-1", state: "done" });
    // A settled card offers nothing further.
    expect(await page.getByRole("button", { name: "Retry", exact: true }).count()).toBe(0);
  } finally { await browser.close(); }
}, 20_000);

/** Runs `body` on a fresh page with the sheet open. */
async function inSheet(search: string, body: (page: Page) => Promise<void>) {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, search);
    await openSheet(page);
    await body(page);
  } finally { await browser.close(); }
}
const ask = async (page: Page, text = "please retry the failed task") => { await page.keyboard.type(text); await page.keyboard.press("Enter"); };
const recordedCount = (page: Page) => page.evaluate(() => (window as any).recorded.length);

browserTest("assistant_proposal_takes_the_composer_and_focus_and_dismissing_returns_the_composer_with_a_receipt", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    await ask(page);
    const prompt = page.getByRole("region", { name: "Retry task" });
    await prompt.waitFor();
    expect(await page.locator('input[aria-label="Ask pacer"]').count()).toBe(0);
    // Focus goes to the prompt itself, never to a button, and the keys a reader may still be typing confirm nothing.
    await focused(page, "[data-assistant-prompt]");
    await page.keyboard.press("Enter"); await page.keyboard.press(" ");
    expect(await recordedCount(page)).toBe(0);
    await expect(prompt.getByText("1 of 1").isVisible()).resolves.toBe(true);
    await expect(prompt.getByText("The assistant's note").isVisible()).resolves.toBe(true);
    await prompt.getByRole("button", { name: "Dismiss" }).click();
    await page.locator('input[aria-label="Ask pacer"]').waitFor();
    await focused(page, 'input[aria-label="Ask pacer"]');
    await transcript(page).getByText("You dismissed").waitFor();
    await expect(transcript(page).getByText("Retry task").isVisible()).resolves.toBe(true);
    expect((await page.evaluate(() => (window as any).recorded)).at(-1)).toMatchObject({ cardId: "card-1", state: "dismissed" });
    expect(await page.getByRole("region", { name: "Retry task" }).count()).toBe(0);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_proposal_arriving_while_typing_waits_and_never_takes_the_keys", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?deltas");
    await openSheet(page);
    await ask(page);
    // While the turn runs the composer stays, with Stop reachable and no prompt yet.
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.keyboard.type("and also the budget ");
    // The turn ends with a proposal mid-draft: it waits behind a button, is announced, and every key stays in the draft.
    const waiting = page.getByRole("button", { name: "1 proposal waiting" });
    await waiting.waitFor();
    await page.keyboard.type("sgts");
    const input = page.locator('input[aria-label="Ask pacer"]');
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await input.inputValue()).toBe("and also the budget sgts");
    expect(await page.getByRole("region", { name: "Retry task" }).count()).toBe(0);
    expect(await page.evaluate(() => (window as any).pageKeys)).toEqual([]);
    expect(await announced(page)).toContain("pacer needs your answer: Retry task");
    await waiting.click();
    const prompt = page.getByRole("region", { name: "Retry task" });
    await prompt.waitFor();
    await focused(page, "[data-assistant-prompt]");
    await prompt.getByRole("button", { name: "Reply instead" }).click();
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await input.inputValue()).toBe("and also the budget sgts");
    // The card stays pending; the same control brings it back.
    expect(await recordedCount(page)).toBe(0);
    await waiting.click();
    await prompt.waitFor();
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_proposal_that_waited_for_a_draft_takes_over_once_the_draft_is_abandoned", async () => {
  await inSheet("?hold", async page => {
    await ask(page);
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.keyboard.type("hm");
    await finish(page, "turn-1");
    await page.getByRole("button", { name: "1 proposal waiting" }).waitFor();
    // Clearing the field to type something else is still typing.
    await page.keyboard.press("Backspace"); await page.keyboard.press("Backspace");
    await page.keyboard.type("so");
    expect(await page.locator('input[aria-label="Ask pacer"]').inputValue()).toBe("so");
    await page.keyboard.press("Backspace"); await page.keyboard.press("Backspace");
    await page.getByRole("region", { name: "Retry task" }).waitFor({ timeout: 5000 });
    await focused(page, "[data-assistant-prompt]");
  });
}, 30_000);

browserTest("assistant_queue_does_not_send_while_a_proposal_waits_for_a_draft", async () => {
  await inSheet("?hold", async page => {
    await ask(page);
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "queued behind it");
    await page.keyboard.type("still typing");
    await finish(page, "turn-1");
    await queueCards(page).getByText("Queued · sends after you answer the proposal").waitFor();
    await page.waitForTimeout(700);
    expect(await askedTexts(page)).toEqual(["please retry the failed task"]);
  });
}, 30_000);

browserTest("assistant_keys_in_the_sheet_never_run_page_shortcuts", async () => {
  await inSheet("", async page => {
    await ask(page);
    await page.locator("[data-assistant-prompt]").waitFor();
    await focused(page, "[data-assistant-prompt]");
    const pageKeys = () => page.evaluate(() => (window as any).pageKeys);
    const mash = async () => { for (const k of ["s", "g", "t"]) await page.keyboard.press(k); };
    await mash(); await page.keyboard.press("Enter");
    expect(await pageKeys()).toEqual([]);
    for (const selector of [".pc-assistant-prompt .pc-btn", ".pc-aurora__log", '[aria-label="Close assistant"]']) { await page.locator(selector).first().focus(); await mash(); }
    expect(await pageKeys()).toEqual([]);
    // The focused control goes away: the keys are still the sheet's, not the page's.
    await page.evaluate(() => (document.activeElement as HTMLElement).blur());
    await mash();
    expect(await pageKeys()).toEqual([]);
    // Command-key shortcuts of the app still work from the sheet, and plain ones work again on the page.
    await page.locator("[data-assistant-prompt]").focus();
    await page.keyboard.press("Meta+9");
    expect(await pageKeys()).toEqual(["Meta-9"]);
    await page.getByRole("button", { name: "Sample action" }).focus();
    await page.keyboard.press("s");
    expect(await pageKeys()).toEqual(["Meta-9", "s"]);
    // With focus on nothing, Escape closes the sheet and is not the page's Escape.
    await page.locator("[data-assistant-prompt]").focus();
    await page.evaluate(() => (document.activeElement as HTMLElement).blur());
    await page.keyboard.press("Escape");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
    expect(await page.evaluate(() => (window as any).pageEscapes)).toBe(0);
  });
}, 30_000);

browserTest("assistant_losing_the_service_mid_draft_keeps_focus_and_the_keys_in_the_draft", async () => {
  await inSheet("", async page => {
    await page.keyboard.type("half a ");
    const status = (available: boolean) => page.evaluate(on => { (window as any).assistantStatus = { ...(window as any).assistantStatus, available: on, reason: "Offline." }; document.dispatchEvent(new Event("visibilitychange")); }, available);
    await status(false);
    await page.locator("[data-assistant-refusal]").waitFor();
    await page.waitForTimeout(100);
    await page.keyboard.type("question s");
    expect(await page.locator('input[aria-label="Ask pacer"]').inputValue()).toBe("half a question s");
    // Back again while the reader is on the page: focus stays where they put it.
    await page.getByRole("button", { name: "Sample action" }).focus();
    await status(true);
    await page.locator("[data-assistant-refusal]").waitFor({ state: "detached" });
    await page.waitForTimeout(100);
    expect(await page.evaluate(() => document.activeElement?.textContent)).toBe("Sample action");
  });
}, 30_000);

browserTest("assistant_focus_returns_to_the_composer_when_stop_goes_away_under_it", async () => {
  await inSheet("?hold", async page => {
    await ask(page, "What needs me today?");
    await page.getByRole("button", { name: "Stop answer" }).focus();
    await finish(page, "turn-1");
    await focused(page, 'input[aria-label="Ask pacer"]');
  });
}, 30_000);

const ranOps = (page: Page) => page.evaluate(() => (window as any).recorded.filter((r: any) => r.op).map((r: any) => r.op));

browserTest("assistant_rapid_clicks_or_a_held_enter_confirm_only_the_proposal_they_began_on", async () => {
  await inSheet("?two", async page => {
    await ask(page);
    const retry = page.getByRole("button", { name: "Retry", exact: true });
    await retry.click({ trial: true });
    const box = (await retry.boundingBox())!, x = box.x + box.width / 2, y = box.y + box.height / 2;
    // Steady clicking on one spot for over a second: the second proposal takes the same place and must not take the clicks.
    for (let n = 0; n < 8; n++) { await page.mouse.click(x, y); await page.waitForTimeout(150); }
    expect(await ranOps(page)).toEqual(["dispatch.retry"]);
    const stop = page.getByRole("button", { name: "Stop task", exact: true });
    expect(await stop.count()).toBe(1);
    // After a pause a new click is an answer.
    await stop.click();
    await page.waitForFunction(() => (window as any).recorded.some((r: any) => r.op === "dispatch.stop"));
  });
  await inSheet("?two", async page => {
    await ask(page);
    const retry = page.getByRole("button", { name: "Retry", exact: true });
    await retry.click({ trial: true });
    await retry.focus();
    await page.keyboard.down("Enter");
    await page.getByRole("region", { name: "Stop task" }).waitFor();
    for (let n = 0; n < 12; n++) { await page.locator(".pc-assistant-prompt .pc-btn--primary").focus(); await page.keyboard.down("Enter"); await page.waitForTimeout(100); }
    await page.keyboard.up("Enter");
    expect(await ranOps(page)).toEqual(["dispatch.retry"]);
    await page.waitForTimeout(800);
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).recorded.some((r: any) => r.op === "dispatch.stop"));
  });
}, 60_000);

browserTest("assistant_a_double_click_on_refresh_card_does_not_confirm_the_refreshed_card", async () => {
  await inSheet("?conflict", async page => {
    await ask(page);
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    const refresh = page.getByRole("button", { name: "Refresh card" });
    await refresh.click({ trial: true });
    const box = (await refresh.boundingBox())!;
    await page.mouse.click(box.x + 20, box.y + box.height / 2); await page.waitForTimeout(150); await page.mouse.click(box.x + 20, box.y + box.height / 2);
    await page.waitForTimeout(400);
    expect(await ranOps(page)).toEqual([]);
    await page.getByRole("button", { name: "Retry", exact: true }).waitFor();
  });
}, 30_000);

browserTest("assistant_second_enter_during_the_ask_sends_once_and_keeps_what_is_typed_meanwhile", async () => {
  await inSheet("?hold", async page => {
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await finish(page, "turn-1");
    await page.getByRole("button", { name: "Send", exact: true }).waitFor();
    await page.evaluate(() => { (window as any).askDelay = 600; });
    await page.keyboard.type("second"); await page.keyboard.press("Enter"); await page.keyboard.press("Enter");
    const input = page.locator('input[aria-label="Ask pacer"]');
    expect(await input.inputValue()).toBe("");
    await page.keyboard.type("my follow up");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    await page.waitForTimeout(200);
    expect(await input.inputValue()).toBe("my follow up");
    expect(await queueCards(page).count()).toBe(0);
    await finish(page, "turn-2");
    await page.waitForTimeout(1000);
    expect(await askedTexts(page)).toEqual(["first", "second"]);
  });
}, 30_000);

browserTest("assistant_a_failed_ask_gives_the_question_back_unless_something_new_was_typed", async () => {
  await inSheet("?hold", async page => {
    const input = page.locator('input[aria-label="Ask pacer"]');
    await page.evaluate(() => { (window as any).failNextAsk = "Refused."; });
    await ask(page, "what now");
    await page.getByText("Refused.").waitFor();
    expect(await input.inputValue()).toBe("what now");
    // A suggestion is not the draft: it neither clears nor replaces it.
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await input.inputValue()).toBe("what now");
  });
}, 30_000);

browserTest("assistant_a_stopped_queue_stays_paused_when_the_next_typed_question_fails", async () => {
  for (const stopFirst of [true, false]) await inSheet("?hold", async page => {
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    if (stopFirst) {
      await queueUp(page, "queued one");
      await page.getByRole("button", { name: "Stop answer" }).click();
      await queueCards(page).getByText("Queued · paused because you stopped the answer").waitFor();
    } else {
      // Paused by a follow-up the service refused, instead of by Stop.
      await queueUp(page, "queued one");
      await page.evaluate(() => { (window as any).failNextAsk = "Refused."; });
      await finish(page, "turn-1");
      await queueCards(page).getByText("Queued · paused").waitFor();
    }
    await page.getByRole("button", { name: "Send", exact: true }).waitFor();
    const before = await page.evaluate(() => (window as any).askAttempts.length);
    await page.evaluate(() => { (window as any).failNextAsk = "Daily limit."; });
    await page.locator('input[aria-label="Ask pacer"]').fill("typed new"); await page.keyboard.press("Enter");
    await page.getByText("Daily limit.").first().waitFor();
    await page.waitForTimeout(900);
    expect(await page.evaluate(n => (window as any).askAttempts.slice(n).map((a: any) => a.text), before)).toEqual(["typed new"]);
    // A question the service takes clears the pause.
    await page.keyboard.press("Enter");
    await queueCards(page).getByText("Queued · sends when this answer finishes").waitFor();
    await finish(page, "turn-2");
    await page.waitForFunction(() => (window as any).asked.at(-1).text === "queued one");
  });
}, 60_000);

browserTest("assistant_a_late_second_stop_does_not_release_the_stopped_queue", async () => {
  await inSheet("?hold", async page => {
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "queued one");
    // Two presses: the first one's cancel ends the turn, the second's "nothing to cancel" answer arrives after that.
    await page.evaluate(() => { (window as any).cancelReplies = [{ cancelled: true }, { cancelled: false, after: 900 }]; (document.querySelector('[aria-label="Stop answer"]') as HTMLElement).click(); (document.querySelector('[aria-label="Stop answer"]') as HTMLElement).click(); });
    await queueCards(page).getByText("Queued · paused because you stopped the answer").waitFor();
    await page.waitForTimeout(1600);
    expect(await askedTexts(page)).toEqual(["first"]);
  });
}, 30_000);

browserTest("assistant_failed_reads_during_a_drop_do_not_abandon_the_turn", async () => {
  await inSheet("?drop", async page => {
    await page.evaluate(() => { (window as any).failReads = 2; });
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await transcript(page).getByText("Three tasks need you.").waitFor({ timeout: 10_000 });
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    expect(await page.getByText("could not be reached").count()).toBe(0);
  });
}, 30_000);

browserTest("assistant_a_turn_lost_to_failed_reads_keeps_its_question_and_resumes_on_reconnect_or_reopen", async () => {
  for (const way of ["reconnect", "reopen"]) await inSheet("?drop&deadreads", async page => {
    await page.evaluate(() => { (window as any).failReads = 1000; });
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await page.getByText("Reopen the sheet to follow it.").waitFor({ timeout: 10_000 });
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    await page.evaluate(() => { (window as any).failReads = 0; });
    if (way === "reconnect") { await page.evaluate(() => (window as any).setConnected(false)); await page.waitForTimeout(50); await page.evaluate(() => (window as any).setConnected(true)); }
    else { await page.keyboard.press("Meta+j"); await page.waitForFunction(() => document.querySelector(".pc-aurora")!.getAttribute("data-state") === "closed"); await page.keyboard.press("Meta+j"); }
    await transcript(page).getByText("Three tasks need you.").waitFor({ timeout: 10_000 });
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    expect(await page.getByText("Reopen the sheet to follow it.").count()).toBe(0);
  });
}, 60_000);

browserTest("assistant_follow_ups_typed_while_a_new_chats_first_question_is_on_its_way_are_queued", async () => {
  await inSheet("?hold", async page => {
    await page.evaluate(() => { (window as any).askDelay = 1500; });
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    for (let n = 1; n <= 5; n++) { await queueUp(page, `f${n}`); await page.waitForTimeout(50); }
    expect(await askedTexts(page)).toEqual([]);
    await expect(queueCards(page).getByRole("listitem").count()).resolves.toBe(5);
    await queueUp(page, "f6");
    await page.getByText("Five follow-ups are already waiting.").waitFor();
    expect(await page.locator('input[aria-label="Ask pacer"]').inputValue()).toBe("f6");
    await queueCards(page).getByRole("listitem").nth(1).getByRole("button", { name: "Remove" }).click();
    await page.waitForFunction(() => (window as any).asked.length === 1);
    await page.waitForFunction(() => JSON.parse(sessionStorage.getItem("pacer.assistant.queue.v1") ?? "{}")["conv-1"]?.length === 4);
    await expect(queueCards(page).getByRole("listitem").count()).resolves.toBe(4);
    await page.evaluate(() => { (window as any).askDelay = 0; });
    await finish(page, "turn-1");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await page.evaluate(() => (window as any).asked.map((a: any) => [a.text, a.conversationId]))).toEqual([["first", undefined], ["f1", "conv-1"]]);
  });
}, 30_000);

browserTest("assistant_early_follow_ups_survive_a_failed_first_question_and_never_enter_another_chat", async () => {
  await inSheet("?hold", async page => {
    await page.evaluate(() => { (window as any).askDelay = 800; (window as any).failAfterDelay = "Refused."; });
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "early one");
    await page.getByText("Refused.").waitFor();
    await queueCards(page).getByText("Queued · paused").waitFor();
    await queueCards(page).getByText("early one").waitFor();
    expect(await page.locator('input[aria-label="Ask pacer"]').inputValue()).toBe("first");
    await page.locator('input[aria-label="Ask pacer"]').fill("");
    await page.evaluate(() => (window as any).assistantEntry.ask({ newConversation: true }));
    await queueCards(page).waitFor({ state: "detached" });
    expect(await page.locator('input[aria-label="Ask pacer"]').inputValue()).toBe("early one");
  });
}, 30_000);

browserTest("assistant_a_conflict_that_is_not_a_changed_revision_fails_with_its_own_words", async () => {
  await inSheet("?conflict&ineligible", async page => {
    await ask(page);
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    await transcript(page).getByText("Work is not eligible for another attempt").waitFor();
    await transcript(page).getByText("Failed", { exact: true }).waitFor();
    expect(await page.getByRole("button", { name: "Refresh card" }).count()).toBe(0);
    await page.locator('input[aria-label="Ask pacer"]').waitFor();
  });
}, 30_000);

browserTest("assistant_shows_history_from_a_service_that_sends_no_journal", async () => {
  await inSheet("?oldservice", async page => {
    await transcript(page).getByText("please retry the failed task").waitFor();
    await transcript(page).getByText("I suggest a retry.").waitFor();
    await transcript(page).locator(".pc-assistant-receipt").getByText("Done", { exact: true }).waitFor();
  });
}, 30_000);

browserTest("assistant_try_again_reopens_a_card_that_was_set_aside", async () => {
  await inSheet("?failretry", async page => {
    await ask(page);
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    const again = transcript(page).getByRole("button", { name: "Try again" });
    await again.click();
    await page.getByRole("button", { name: "Reply instead" }).click();
    await again.click();
    await page.getByRole("region", { name: "Retry task" }).waitFor();
  });
}, 30_000);

browserTest("assistant_queue_says_in_words_that_the_assistant_is_unavailable", async () => {
  await inSheet("?hold", async page => {
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "queued one");
    await page.evaluate(() => { (window as any).assistantStatus = { ...(window as any).assistantStatus, available: false, reason: "Daily limit." }; document.dispatchEvent(new Event("visibilitychange")); });
    await page.locator("[data-assistant-refusal]").waitFor();
    await finish(page, "turn-1");
    await queueCards(page).getByText("Queued · waits until the assistant is available").waitFor();
  });
}, 30_000);

browserTest("assistant_two_proposals_are_answered_oldest_first", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?two");
    await openSheet(page);
    await ask(page);
    await page.getByRole("region", { name: "Retry task" }).getByText("1 of 2").waitFor();
    await page.getByRole("button", { name: "Dismiss" }).click();
    const second = page.getByRole("region", { name: "Stop task" });
    await second.getByText("1 of 1").waitFor();
    await focused(page, "[data-assistant-prompt]");
    expect(await page.locator('input[aria-label="Ask pacer"]').count()).toBe(0);
    await second.getByRole("button", { name: "Stop task", exact: true }).click();
    await page.locator('input[aria-label="Ask pacer"]').waitFor();
    await transcript(page).getByText("You dismissed").waitFor();
    await transcript(page).getByText("Done.").waitFor();
    expect((await page.evaluate(() => (window as any).recorded)).filter((r: any) => r.op).map((r: any) => r.op)).toEqual(["dispatch.stop"]);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_conflict_shows_the_stale_copy_with_refresh_card_and_edits_reach_the_action", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?conflict");
    await openSheet(page);
    await ask(page);
    const prompt = page.getByRole("region", { name: "Retry task" });
    await prompt.getByLabel("Feedback for the new attempt").fill("use the other worktree");
    await prompt.getByRole("button", { name: "Retry", exact: true }).click();
    await prompt.getByText("This changed after the assistant suggested it. Refresh the card to use the current state.").waitFor();
    expect(await page.locator('input[aria-label="Ask pacer"]').count()).toBe(0);
    expect(await prompt.getByRole("button", { name: "Retry", exact: true }).count()).toBe(0);
    await prompt.getByRole("button", { name: "Refresh card" }).click();
    await prompt.getByRole("button", { name: "Retry", exact: true }).waitFor();
    expect(await page.evaluate(() => (window as any).refreshes)).toEqual([{ turnId: "turn-1", cardId: "card-1" }]);
    await prompt.getByRole("button", { name: "Retry", exact: true }).click();
    await transcript(page).getByText("Done.").waitFor();
    await page.locator('input[aria-label="Ask pacer"]').waitFor();
    expect(await page.evaluate(() => (window as any).recorded.filter((r: any) => r.op === "dispatch.retry").map((r: any) => r.params.feedback))).toEqual(["use the other worktree"]);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

const announced = (page: Page) => page.locator("[data-assistant-announcer]").textContent();

browserTest("assistant_failed_proposal_leaves_a_receipt_that_can_be_tried_again_with_the_edits_kept", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?failretry");
    await openSheet(page);
    await ask(page);
    const prompt = page.getByRole("region", { name: "Retry task" });
    await prompt.getByLabel("Feedback for the new attempt").fill("second try");
    await prompt.getByRole("button", { name: "Retry", exact: true }).click();
    // The failure is a receipt with the reason and a way back; the composer returns and the failure is announced once.
    await transcript(page).getByText("The task is already running.").waitFor();
    await transcript(page).getByText("Failed", { exact: true }).waitFor();
    await page.locator('input[aria-label="Ask pacer"]').waitFor();
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await announced(page)).toContain("Retry task failed");
    await transcript(page).getByRole("button", { name: "Try again" }).click();
    const again = page.getByRole("region", { name: "Retry task" });
    await again.waitFor();
    await focused(page, "[data-assistant-prompt]");
    await again.getByText("The task is already running.").waitFor();
    expect(await again.getByLabel("Feedback for the new attempt").inputValue()).toBe("second try");
    expect(await page.locator('input[aria-label="Ask pacer"]').count()).toBe(0);
    // Nothing runs until the user chooses again.
    expect(await page.evaluate(() => (window as any).recorded.filter((r: any) => r.op === "dispatch.retry").length)).toBe(0);
    await again.getByRole("button", { name: "Retry", exact: true }).click();
    await transcript(page).getByText("Done.").waitFor();
    expect(await transcript(page).getByRole("button", { name: "Try again" }).count()).toBe(0);
    const log = await page.evaluate(() => (window as any).recorded);
    expect(log.filter((r: any) => r.state).map((r: any) => r.state)).toEqual(["failed", "done"]);
    expect(log.filter((r: any) => r.op === "dispatch.retry").map((r: any) => r.params.feedback)).toEqual(["second try"]);
    expect(await announced(page)).toContain("Retry task done");
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_says_so_when_a_finished_action_could_not_be_recorded", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?recordfail");
    await openSheet(page);
    await ask(page);
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    await transcript(page).getByText(/could not save this/).waitFor();
    // The action ran once and is shown as done, with the warning; it is not offered again.
    expect(await page.evaluate(() => (window as any).recorded.filter((r: any) => r.op === "dispatch.retry").length)).toBe(1);
    expect(await transcript(page).getByRole("button", { name: "Try again" }).count()).toBe(0);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_draws_a_receipt_for_a_settled_card_on_a_turn_saved_without_journal_items", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?legacy");
    await openSheet(page);
    const receipt = transcript(page).locator(".pc-assistant-receipt");
    await receipt.getByText("Retry task").waitFor();
    await receipt.getByText("Done", { exact: true }).waitFor();
    expect(await page.getByRole("region", { name: "Retry task" }).count()).toBe(0);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_announces_a_dismissed_proposal_once", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    await ask(page);
    await page.getByRole("button", { name: "Dismiss" }).click();
    await transcript(page).getByText("You dismissed").waitFor();
    expect(await announced(page)).toBe("You dismissed: Retry task.");
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_prompt_draws_the_hosts_question_and_rows_and_the_receipt_names_the_task_with_its_time", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?facts");
    await openSheet(page);
    await ask(page);
    const prompt = page.getByRole("region", { name: "Retry Fix updater banner?" });
    await prompt.waitFor();
    expect(await prompt.locator("dt").allTextContents()).toEqual(["Task", "Changes"]);
    expect(await prompt.locator("dd").allTextContents()).toEqual(["Fix updater banner · Failed", "Starts a new attempt in the same worktree when it still exists."]);
    // The rows replace the summary; a fact is not stated twice.
    expect(await prompt.getByText("as a new attempt in the same worktree when it still exists, on the executor").count()).toBe(0);
    await prompt.getByRole("button", { name: "Dismiss" }).click();
    const receipt = transcript(page).locator(".pc-assistant-receipt");
    await receipt.getByText("You dismissed").waitFor();
    expect(await receipt.textContent()).toContain("You dismissed: Retry Fix updater banner");
    expect(await receipt.locator("time").count()).toBe(1);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_escape_closes_the_sheet_but_never_dismisses_a_proposal", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    await ask(page);
    await page.getByRole("region", { name: "Retry task" }).waitFor();
    await focused(page, "[data-assistant-prompt]");
    await page.keyboard.press("Escape");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
    await page.keyboard.press("Meta+j");
    await focused(page, "[data-assistant-prompt]");
    expect(await recordedCount(page)).toBe(0);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_proposal_fits_phone_width_with_touch_sized_controls", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 375, height: 780 } });
    await open(page, built, "?two");
    await openSheet(page);
    await ask(page);
    const prompt = page.getByRole("region", { name: "Retry task" });
    await prompt.waitFor();
    expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth)).toBe(true);
    const box = (await prompt.boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(375);
    for (const name of ["Retry", "Dismiss", "Reply instead"]) {
      const button = (await prompt.getByRole("button", { name, exact: true }).boundingBox())!;
      expect(button.height).toBeGreaterThanOrEqual(36);
    }
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_sheet_fits_phone_width_with_a_visible_input_and_forced_colors_drops_the_aurora", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 375, height: 812 } });
    await open(page, built);
    await openSheet(page);
    const input = page.getByLabel("Ask pacer");
    await input.waitFor();
    const box = (await input.boundingBox())!;
    expect(box.width).toBeGreaterThan(150);
    expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth)).toBe(true);
    // The full-screen sheet covers the page, so the page behind it cannot take focus.
    await page.waitForFunction(() => !!document.getElementById("main-content")!.closest("[inert]"), undefined, { timeout: 2000 });
    await page.keyboard.press("Escape");
    await page.waitForFunction(() => !document.getElementById("main-content")!.closest("[inert]"), undefined, { timeout: 2000 });
    await page.keyboard.press("Meta+j");
    await page.emulateMedia({ forcedColors: "active" });
    expect(await page.locator(".pc-aurora__glow").evaluate(el => getComputedStyle(el).display)).toBe("none");
    await page.emulateMedia({ forcedColors: "none" });
    // The narrow sheet has a close icon (no expand), and closing from the pill returns focus to the re-shown pill.
    await focused(page, 'input[aria-label="Ask pacer"]');
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "Open assistant" }).click({ timeout: 5000 });
    expect(await page.getByRole("button", { name: "Expand assistant" }).count()).toBe(0);
    await page.getByRole("button", { name: "Close assistant" }).click({ timeout: 5000 });
    await focused(page, '[aria-label="Open assistant"]');
  } finally { await browser.close(); }
}, 20_000);

browserTest("assistant_plus_menu_offers_only_what_works_and_the_sheet_never_depends_on_an_opacity_transition", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    // A stalled animation clock (a background WebKit window) must not leave the sheet invisible: no opacity transition.
    const sheet = await page.locator(".pc-aurora").evaluate(el => ({ opacity: getComputedStyle(el).opacity, property: getComputedStyle(el).transitionProperty }));
    expect(sheet.opacity).toBe("1");
    expect(sheet.property).not.toContain("opacity");
    // The decorative glow is nonmodal: page content outside the column stays clickable.
    expect(await page.locator('.pc-aurora').evaluate(el => {
      const box = el.getBoundingClientRect();
      return !!document.elementFromPoint(box.right - 20, box.bottom - 30)?.closest('.pc-aurora-layer');
    })).toBe(false);
    // Before any conversation the menu offers only the context choice.
    const plus = page.getByRole("button", { name: "Conversation options" });
    await plus.click();
    expect(await page.getByRole("menuitem").allTextContents()).toEqual(["Change context", "Mention a task, agent or repository"]);
    await focused(page, '[role="menuitem"]');
    await page.keyboard.press("Escape");
    await focused(page, '[aria-label="Conversation options"]');
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open"); // Escape closed the menu only
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await page.getByRole("log", { name: "Conversation" }).getByText("Three tasks need you.").waitFor();
    await plus.click();
    await focused(page, '[role="menuitem"]');
    expect(await page.getByRole("menuitem").allTextContents()).toEqual(["New conversation", "Change context", "Mention a task, agent or repository"]);
    await page.getByRole("menuitem", { name: "New conversation" }).click();
    await focused(page, '[aria-label="Conversation options"]'); // focus is not dropped
    await expect(page.getByRole("log", { name: "Conversation" }).getByText("Three tasks need you.").count()).resolves.toBe(0);
    // Tabbing out of the menu closes it; while an answer is pending the disabled New conversation item is not offered.
    await plus.click();
    await focused(page, '[role="menuitem"]');
    await page.keyboard.press("Tab");
    await page.getByRole("menu").waitFor({ state: "detached", timeout: 2000 });
    // Closing the sheet with the menu open closes the menu too: it is not open when the sheet comes back.
    await plus.click();
    await focused(page, '[role="menuitem"]');
    await page.keyboard.press("Meta+j");
    await page.waitForFunction(() => document.querySelector(".pc-aurora")?.getAttribute("data-state") === "closed", undefined, { timeout: 2000 });
    // Checked while the sheet is closed, before reopening moves focus (which would close the menu by itself).
    await page.waitForFunction(() => document.querySelectorAll('[role="menu"]').length === 0, undefined, { timeout: 2000 });
    await page.keyboard.press("Meta+j");
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await page.evaluate(() => document.querySelectorAll('[role="menu"]').length)).toBe(0);
    // Forced colors keep a visible focus indicator on the composer row.
    await page.emulateMedia({ forcedColors: "active" });
    await page.getByLabel("Ask pacer").focus();
    expect(await page.locator(".pc-aurora-composer").evaluate(el => getComputedStyle(el).outlineStyle)).not.toBe("none");
    await page.emulateMedia({ forcedColors: "none" });
    // The chips stay above the input, and the composer's controls are 32px as on the board.
    await page.getByRole("button", { name: "Summarise today’s dispatch" }).waitFor();
    const sizes = await page.evaluate(() => ({ tool: document.querySelector(".pc-aurora-tool")!.getBoundingClientRect().width, send: document.querySelector(".pc-aurora-send")!.getBoundingClientRect().width }));
    expect(sizes).toEqual({ tool: 32, send: 32 });
  } finally { await browser.close(); }
}, 30_000);

const transcript = (page: Page) => page.getByRole("log", { name: "Conversation" });

browserTest("assistant_folds_a_finished_turns_tool_work_into_one_button_that_opens_its_lines", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?tools");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    const run = transcript(page).getByRole("button", { name: "Checked 2 things · 0.8s" });
    await run.waitFor();
    await expect(run.getAttribute("aria-expanded")).resolves.toBe("false");
    expect(await transcript(page).locator(".pc-assistant-tool").count()).toBe(0);
    await run.click();
    await expect(run.getAttribute("aria-expanded")).resolves.toBe("true");
    expect(await transcript(page).locator(".pc-assistant-tool").count()).toBe(2);
    // A line opens to its result in selectable text.
    const line = transcript(page).getByRole("button", { name: /Read 3 tasks that need you/ });
    await line.click();
    await expect(line.getAttribute("aria-expanded")).resolves.toBe("true");
    expect(await transcript(page).locator("pre").first().textContent()).toContain("Fix updater banner");
    expect(await transcript(page).locator("pre").first().evaluate(el => getComputedStyle(el).userSelect)).not.toBe("none");
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_shows_a_live_turns_tool_work_open_with_failed_in_words", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?live");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    const log = transcript(page);
    await log.getByText("Reading pacer").waitFor();
    expect(await log.locator(".pc-assistant-tool").count()).toBe(3);
    await expect(log.locator(".pc-assistant-run button[aria-expanded]").first().getAttribute("aria-expanded")).resolves.toBe("true");
    expect(await log.locator(".pc-assistant-tool", { hasText: "Read task Fix updater banner" }).textContent()).toContain("Failed");
    expect(await log.locator(".pc-assistant-tool", { hasText: "Claude weekly usage" }).textContent()).toContain("Running");
    // The question is shown once, and the live work is outside what the log announces.
    expect(await log.locator(".pc-aurora-msg").count()).toBe(1);
    expect(await page.evaluate(() => !!document.querySelector('.pc-aurora__log [aria-live="off"] .pc-assistant-run'))).toBe(true);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_with_only_legacy_stream_frames_still_shows_the_answer", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    // The stream carries only status, delta and done: the partial text shows, then the finished answer.
    await page.getByText("partial text that must not be announced").waitFor();
    await transcript(page).getByText("Three tasks need you.").waitFor();
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    expect(await transcript(page).locator(".pc-assistant-run").count()).toBe(0);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_reconnects_to_a_dropped_stream_without_duplicate_rows", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?drop");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await transcript(page).getByText("Three tasks need you.").waitFor({ timeout: 10_000 });
    expect(await page.evaluate(() => (window as any).streams.length)).toBe(2);
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    expect(await transcript(page).getByRole("button", { name: /Checked 1 thing/ }).count()).toBe(1);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_opened_on_a_running_turn_follows_it_without_a_second_question", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?running");
    await openSheet(page);
    const log = transcript(page);
    await log.getByText("Earlier question").waitFor();
    await log.getByText("Reading pacer").waitFor();
    expect(await log.getByText("What is still running?").count()).toBe(1);
    await log.getByText("Finished the check.").waitFor({ timeout: 10_000 });
    expect(await log.getByText("What is still running?").count()).toBe(1);
    expect(await page.evaluate(() => (window as any).streams)).toEqual(["turn-run"]);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_starting_a_new_conversation_detaches_from_a_running_turn_and_nothing_lands_late", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?live");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await transcript(page).getByText("Reading pacer").waitFor();
    await page.evaluate(() => (window as any).assistantEntry.ask({ newConversation: true }));
    await page.waitForFunction(() => document.querySelectorAll(".pc-aurora-msg").length === 0);
    expect(await page.evaluate(() => (window as any).aborted)).toEqual(["turn-1"]);
    // The old turn finishes on the service at 2.5 s; none of it may appear in the new conversation.
    await page.waitForTimeout(3200);
    expect(await transcript(page).locator(".pc-aurora-msg, .pc-assistant-run, .pc-aurora-reply").count()).toBe(0);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_follows_a_turn_with_one_follower_when_the_opening_fetch_races_a_send", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?race");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await transcript(page).getByText("Three tasks need you.").waitFor({ timeout: 10_000 });
    await page.waitForTimeout(800);
    expect(await page.evaluate(() => (window as any).streams)).toEqual(["turn-1"]);
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    expect(await transcript(page).getByText("Three tasks need you.").count()).toBe(1);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_stop_cancels_a_resumed_turn", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?running");
    await openSheet(page);
    await page.getByRole("button", { name: "Stop answer" }).click();
    expect(await page.evaluate(() => (window as any).cancelled)).toEqual(["turn-run"]);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_unmounting_mid_follow_aborts_the_stream", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?live");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await transcript(page).getByText("Reading pacer").waitFor();
    await page.evaluate(() => (window as any).unmount());
    await page.waitForFunction(() => (window as any).aborted.length === 1);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_unmounting_before_the_opening_fetch_lands_starts_no_follower", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?slowopen");
    await openSheet(page);
    await page.evaluate(() => (window as any).unmount());
    // The opening fetch resolves 1.5 s after the sheet opened and names a running turn.
    await page.waitForTimeout(2200);
    expect(await page.evaluate(() => (window as any).streams)).toEqual([]);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_reopening_the_sheet_follows_a_turn_left_running_after_the_poll_limit", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?stall");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await page.getByText("Reopen the sheet to follow it.").waitFor({ timeout: 10_000 });
    const before = await page.evaluate(() => (window as any).streams.length);
    await page.evaluate(() => { (window as any).stallDone = true; });
    await page.keyboard.press("Meta+j");
    await page.waitForFunction(() => document.querySelector(".pc-aurora")!.getAttribute("data-state") === "closed");
    await page.keyboard.press("Meta+j");
    await transcript(page).getByText("Three tasks need you.").waitFor({ timeout: 10_000 });
    expect(await page.getByText("Reopen the sheet to follow it.").count()).toBe(0);
    expect(await page.evaluate(() => (window as any).streams.length)).toBeGreaterThan(before);
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_card_actions_use_the_api_the_app_has_now", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built);
    await openSheet(page);
    await page.keyboard.type("please retry the failed task");
    await page.keyboard.press("Enter");
    const retry = page.getByRole("button", { name: "Retry", exact: true });
    await retry.waitFor();
    // A reconnect gives the app a new api object; a card already on screen must not keep calling the old one.
    await page.evaluate(() => (window as any).swapApi());
    await retry.click();
    await transcript(page).getByText("Done.").waitFor();
    expect(await page.evaluate(() => (window as any).swapped)).toContain("dispatch.retry");
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_does_not_render_earlier_answers_again_on_each_delta", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?history&deltas");
    await openSheet(page);
    await transcript(page).getByText("Answer 0").waitFor();
    const before = await page.evaluate(() => (window as any).proseRenders["Answer 0\n- a"]);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await page.getByText(/piece 5/).first().waitFor();
    await transcript(page).getByText("Three tasks need you.").waitFor();
    expect(await page.evaluate(() => (window as any).proseRenders["Answer 0\n- a"])).toBe(before);
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

browserTest("assistant_hides_only_streaming_text_and_announces_the_finished_answer_once", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?live");
    await openSheet(page);
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await transcript(page).getByText("Reading pacer").waitFor();
    // No focusable control sits inside an aria-hidden subtree.
    expect(await page.evaluate(() => document.querySelectorAll('[aria-hidden="true"] :is(button,a[href],input,select,textarea,[tabindex]:not([tabindex="-1"]))').length)).toBe(0);
    // The run toggle and tool lines are outside what the log announces.
    expect(await page.evaluate(() => { const run = document.querySelector(".pc-assistant-run")!; return !!run.closest('[aria-live="off"]'); })).toBe(true);
    expect(await page.locator("[data-assistant-announcer]").textContent()).toBe("");
    await page.waitForFunction(() => document.querySelector("[data-assistant-announcer]")!.textContent!.length > 0, undefined, { timeout: 10_000 });
    expect(await page.locator("[data-assistant-announcer]").textContent()).toContain("Three tasks need you.");
    await page.close();
  } finally { await browser.close(); }
}, 30_000);

webkitTest("assistant_sheet_is_drawn_in_webkit_with_the_desktop_frame_and_its_close_button_below_the_top_bar", async () => {
  const built = await build();
  const browser = await webkit.launch();
  try {
    for (const reducedMotion of ["no-preference", "reduce"] as const) {
      const page = await browser.newPage({ viewport: { width: 1100, height: 700 }, reducedMotion });
      await open(page, built);
      await page.evaluate(() => document.documentElement.setAttribute("data-pacer-desktop", ""));
      await openSheet(page);
      const probe = await page.evaluate(() => {
        const sheet = document.querySelector(".pc-aurora")!, input = document.querySelector('input[aria-label="Ask pacer"]')!.getBoundingClientRect(), close = document.querySelector('[aria-label="Close assistant"]')!.getBoundingClientRect(), top = document.querySelector(".pc-topbar")!.getBoundingClientRect();
        const hit = document.elementFromPoint(input.left + input.width / 2, input.top + input.height / 2);
        return { opacity: getComputedStyle(sheet).opacity, drawn: !!hit && sheet.contains(hit), inputBottom: input.bottom, closeTop: close.top, topBar: top.bottom, viewport: innerHeight };
      });
      expect(probe.opacity).toBe("1");
      expect(probe.drawn).toBe(true);
      expect(probe.inputBottom).toBeLessThanOrEqual(probe.viewport);
      expect(probe.closeTop).toBeGreaterThanOrEqual(probe.topBar); // the sheet's close button stays below the top bar
      await page.close();
    }
  } finally { await browser.close(); }
}, 40_000);

webkitTest("assistant_plus_menu_items_work_with_the_mouse_in_webkit", async () => {
  const built = await build();
  const browser = await webkit.launch();
  try {
    const page = await browser.newPage({ viewport: { width: 1100, height: 700 } });
    await open(page, built);
    await openSheet(page);
    await page.getByRole("button", { name: "Conversation options" }).click();
    // WebKit does not focus a clicked button; the click must still reach the item.
    await page.getByRole("menuitem", { name: "Change context" }).click();
    await page.getByRole("listbox").waitFor({ timeout: 2000 });
    await page.getByRole("option").first().click();
    // New conversation by mouse once a conversation exists.
    await page.getByRole("button", { name: "What needs me today?" }).click();
    await page.getByRole("log", { name: "Conversation" }).getByText("Three tasks need you.").waitFor();
    await page.getByRole("button", { name: "Conversation options" }).click();
    await page.getByRole("menuitem", { name: "New conversation" }).click();
    await expect(page.getByRole("log", { name: "Conversation" }).getByText("Three tasks need you.").count()).resolves.toBe(0);
  } finally { await browser.close(); }
}, 30_000);

browserTest("unconfigured entry offers explicit account setup without a fade mask and focuses setup", async () => {
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, await build(), "?unconfigured");
    const pill = page.getByRole("button", { name: "Open assistant", exact: true });
    await pill.waitFor(); await pill.focus(); await page.keyboard.press("Meta+j");
    const use = page.getByRole("button", { name: "New chat here: pacer’s agent · Local model", exact: true });
    await use.waitFor(); await focused(page, '[data-assistant-setup]');
    expect(await page.getByRole('heading', { name: 'Choose where the assistant runs', level: 2 }).count()).toBe(1);
    expect(await page.locator('.pc-assistant-setup .pc-agent-mark').count()).toBe(2);
    expect(await page.locator(".pc-aurora__log").evaluate(el => getComputedStyle(el).maskImage)).toBe("none");
    expect(await page.evaluate(() => (window as any).settingsCalls)).toEqual([]);
    await use.click(); await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await page.evaluate(() => (window as any).settingsCalls)).toEqual([{ account: "localmodel", backend: "pacer", runner: null, expect_rev: 4 }]);
  } finally { await browser.close(); }
}, 20_000);

browserTest("hidden button retains shortcut and configured refusal shows reason and hint", async () => {
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage();
    await page.addInitScript(() => localStorage.setItem("pacer.assistant.preferences", JSON.stringify({ showButton: false, stillAurora: true })));
    await open(page, await build());
    await page.waitForSelector(".pc-aurora", { state: "attached" });
    expect(await page.locator(".pc-aurora-launcher").count()).toBe(0);
    await page.evaluate(() => { (window as any).assistantStatus = { available: false, configured: true, reason: "No capacity left.", hint: "Try tomorrow." }; });
    await page.keyboard.press("Meta+j");
    await page.getByText("No capacity left. Try tomorrow.", { exact: true }).waitFor();
    expect(await page.getByLabel("Ask pacer").isDisabled()).toBe(true);
    await focused(page, '[data-assistant-refusal]');
    expect(await page.locator(".pc-aurora__log").evaluate(el => getComputedStyle(el).maskImage)).toBe("none");
  } finally { await browser.close(); }
}, 20_000);

browserTest("pill stays 18px above the status bar or resized dock and exposes only measured dock height", async () => {
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, await build());
    await page.getByRole("button", { name: "Open assistant", exact: true }).waitFor();
    const bodyDoesNotScroll = async () => {
      const body = await page.locator('.pc-body').evaluate(el => ({ top: el.scrollTop, height: el.scrollHeight, client: el.clientHeight }));
      expect(body.top).toBe(0);
      expect(body.height).toBe(body.client);
    };
    const geometry = () => page.evaluate(() => {
      const pill = document.querySelector('.pc-aurora-launcher')!.getBoundingClientRect();
      const edge = (document.querySelector('.pc-dock__panel') ?? document.querySelector('.pc-statusbar'))!.getBoundingClientRect();
      return { gap: edge.top - pill.bottom, height: pill.height, dockHeight: getComputedStyle(document.querySelector('.pc-app')!).getPropertyValue('--pc-dock-height') };
    });
    expect((await geometry()).gap).toBe(18);
    await bodyDoesNotScroll();
    expect((await geometry()).height).toBe(40);
    expect((await geometry()).dockHeight).toBe('0px');
    await page.keyboard.press('Control+Backquote');
    await page.locator('.pc-dock__panel').waitFor();
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.pc-app')!).getPropertyValue('--pc-dock-height') !== '0px');
    expect((await geometry()).gap).toBe(18);
    await bodyDoesNotScroll();
    await page.keyboard.press('Meta+j');
    await focused(page, 'input[aria-label="Ask pacer"]');
    await bodyDoesNotScroll();
    const openGeometry = await page.evaluate(() => {
      const close = document.querySelector('[aria-label="Close assistant"]')!.getBoundingClientRect();
      return { top: close.top, sheetTop: document.querySelector('.pc-aurora')!.getBoundingClientRect().top, frameTop: document.querySelector('.pc-body')!.getBoundingClientRect().top, launchers: document.querySelectorAll('.pc-aurora-launcher').length };
    });
    expect(openGeometry.launchers).toBe(0);
    expect(openGeometry.sheetTop).toBeGreaterThanOrEqual(openGeometry.frameTop + 36 + 8);
    expect(openGeometry.top).toBeGreaterThanOrEqual(openGeometry.sheetTop);
    await page.keyboard.press('Meta+j');
    await bodyDoesNotScroll();
    // Replacing the dock while it remains open must move the observer to the new node.
    await page.locator('.pc-dock__panel').evaluate(el => { (window as any).originalDock = el; el.replaceWith(el.cloneNode(true)); });
    await page.locator('.pc-dock__panel').evaluate(el => { (el as HTMLElement).style.flex = 'none'; (el as HTMLElement).style.height = '220px'; });
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.pc-app')!).getPropertyValue('--pc-dock-height') === '220px');
    expect((await geometry()).gap).toBe(18);
    await bodyDoesNotScroll();
    await page.locator('.pc-dock__panel').evaluate(el => el.replaceWith((window as any).originalDock));
    await page.keyboard.press('Control+Backquote');
    await page.locator('.pc-dock__panel').waitFor({ state: 'detached' });
    expect((await geometry()).dockHeight).toBe('0px');
    expect((await geometry()).gap).toBe(18);
    await bodyDoesNotScroll();
  } finally { await browser.close(); }
}, 20_000);

browserTest("Still aurora suppresses generating animation with normal system motion", async () => {
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ reducedMotion: "no-preference" });
    await page.addInitScript(() => localStorage.setItem("pacer.assistant.preferences", JSON.stringify({ stillAurora: true })));
    await open(page, await build()); await openSheet(page);
    await page.keyboard.type("how is the budget"); await page.keyboard.press("Enter");
    await page.getByText("Thinking…").first().waitFor();
    expect((await animating(page)).every(name => name === "none")).toBe(true);
  } finally { await browser.close(); }
}, 20_000);

browserTest("setup selection with the dock open never scrolls the frame body", async () => {
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const height of [700, 900]) {
      const page = await browser.newPage({ viewport: { width: 1440, height } });
      await open(page, await build(), "?unconfigured");
      await page.getByRole('button', { name: 'Open assistant', exact: true }).waitFor();
      await page.keyboard.press('Control+Backquote');
      await page.locator('.pc-dock').waitFor();
      // The existing rail overflows the frame at 700px even without the assistant.
      const baselineHeight = await page.locator('.pc-body').evaluate(el => el.scrollHeight);
      if (height === 900) expect(baselineHeight).toBe(await page.locator('.pc-body').evaluate(el => el.clientHeight));
      const assertBody = async () => {
        await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
        const body = await page.locator('.pc-body').evaluate(el => ({ top: el.scrollTop, height: el.scrollHeight, client: el.clientHeight }));
        expect(body.top).toBe(0);
        expect(body.height).toBe(baselineHeight);
      };
      await assertBody();
      await page.keyboard.press('Meta+j');
      await focused(page, '[data-assistant-setup]');
      const heading = (await page.getByRole('heading', {name: 'Choose where the assistant runs'}).boundingBox())!;
      const log = (await page.locator('.pc-aurora__log').boundingBox())!;
      expect(heading.y).toBeGreaterThanOrEqual(log.y);
      expect(heading.y + heading.height).toBeLessThanOrEqual(log.y + log.height);
      await assertBody();
      const choose = page.getByRole('button', { name: 'New chat here: pacer’s agent · Local model', exact: true });
      // Reveal the row by scrolling the log, as a person must in a short window.
      // Playwright's generic scrollIntoView also scrolls the pre-existing rail overflow.
      await choose.evaluate(el => {
        const log = el.closest('.pc-aurora__log')!;
        log.scrollTop += Math.max(0, el.getBoundingClientRect().bottom - log.getBoundingClientRect().bottom);
      });
      await assertBody();
      await choose.click();
      await focused(page, 'input[aria-label="Ask pacer"]');
      await assertBody();
      await page.keyboard.press('Escape');
      await assertBody();
      await page.close();
    }
  } finally { await browser.close(); }
}, 20_000);

browserTest("open assistant close button stays below top bar and measured session header with a dock", async () => {
  const browser = await chromium.launch({executablePath:browserPath!,headless:true});
  try {
    for (const height of [700,900]) for (const headerClass of ["pc-session-bar", "pc-page-header"]) {
      const page = await browser.newPage({viewport:{width:1440,height}});
      await open(page,await build());
      await page.keyboard.press("Control+Backquote");
      await page.locator(".pc-dock").waitFor();
      // Model a late-mounted session header in the real shell, including a height change.
      // A session bar sits at the top of main; a page header renders inside the scroll area, as Page does.
      await page.locator(headerClass === "pc-session-bar" ? "#main-content" : "#main-content .pc-main-scroll").evaluate((el,cls)=>el.insertAdjacentHTML("afterbegin",`<header class="${cls} pc-test-header" style="height:80px"><button>Take over</button></header>`),headerClass);
      await openSheet(page);
      for (const headerHeight of [80,120]) {
        await page.locator(".pc-test-header").evaluate((el,height)=>{(el as HTMLElement).style.height=`${height}px`;},headerHeight);
        await page.waitForFunction(()=>{
          const pill=document.querySelector('[aria-label="Close assistant"]')!.getBoundingClientRect();
          const header=document.querySelector('.pc-test-header')!.getBoundingClientRect();
          const top=document.querySelector('.pc-topbar')!.getBoundingClientRect();
          return pill.top >= Math.max(header.bottom,top.bottom)+7;
        });
      }
      const inset = await page.evaluate(()=>document.querySelector(".pc-aurora")!.getBoundingClientRect().bottom-document.querySelector(".pc-aurora__column")!.getBoundingClientRect().bottom);
      expect(inset).toBeCloseTo(18,2);
      await page.close();
    }
  } finally {await browser.close();}
},30000);

browserTest("assistant_log_keeps_the_reader_on_an_older_message_until_they_send", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?history");
    await openSheet(page);
    const log = page.getByRole("log", { name: "Conversation" });
    await page.getByText("Answer 11").waitFor();
    const atBottom = () => log.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight <= 1);
    // The log opens at the newest message once its content overflows.
    await page.waitForFunction(() => { const el = document.querySelector(".pc-aurora__log")!; return el.scrollHeight > el.clientHeight && el.scrollHeight - el.scrollTop - el.clientHeight <= 1; });
    expect(await atBottom()).toBe(true);
    // Scroll up to read, then cause re-renders (typing re-renders the host, as a live poll does): the log stays put.
    // Let the sheet's own scroll event settle first, then scroll up as a reader does.
    await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
    await log.evaluate(el => { el.scrollTop = 40; el.dispatchEvent(new Event("scroll")); });
    await page.locator('input[aria-label="Ask pacer"]').pressSequentially("why");
    await page.waitForTimeout(100);
    expect(await log.evaluate(el => el.scrollTop)).toBe(40);
    // Scrolling back down to the newest message pins the log again.
    await log.evaluate(el => { el.scrollTop = el.scrollHeight; el.dispatchEvent(new Event("scroll")); });
    // The sheet's own scroll can land short of the bottom when content grows first (a streaming answer); that keeps the pin.
    await log.evaluate(el => {
      const grow = document.createElement("div"); grow.style.height = "300px"; grow.style.flex = "none"; grow.className = "pc-test-grow"; el.append(grow);
      el.scrollTop = el.scrollTop + 10; el.dispatchEvent(new Event("scroll"));
    });
    await page.locator('input[aria-label="Ask pacer"]').pressSequentially("!");
    await page.waitForFunction(() => { const el = document.querySelector(".pc-aurora__log")!; return el.scrollHeight - el.scrollTop - el.clientHeight <= 1; });
    await log.evaluate(el => el.querySelector(".pc-test-grow")?.remove());
    // Sending returns to the newest message.
    await page.keyboard.press("Enter");
    await page.getByText("Three tasks need you.").last().waitFor();
    await page.waitForFunction(() => { const el = document.querySelector(".pc-aurora__log")!; return el.scrollHeight - el.scrollTop - el.clientHeight <= 1; });
  } finally { await browser.close(); }
}, 20_000);

browserTest("assistant_expands_to_the_full_content_area_and_restores", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?history");
    await openSheet(page);
    const sheet = page.locator(".pc-aurora");
    const before = await sheet.evaluate(el => el.getBoundingClientRect().height);
    await page.getByRole("button", { name: "Expand assistant" }).click();
    const restore = page.getByRole("button", { name: "Collapse assistant" });
    await restore.waitFor();
    // The size animates: wait for it to settle.
    await page.waitForFunction(h => document.querySelector(".pc-aurora")!.getBoundingClientRect().height > h + 200 && !document.getAnimations().some(a => a instanceof CSSTransition && a.transitionProperty.includes("height")), before);
    // The expanded sheet stops below the top bar, and its close button stays inside it.
    const [close, top, bar] = await Promise.all([page.getByRole("button", { name: "Close assistant" }).evaluate(el => el.getBoundingClientRect().top), sheet.evaluate(el => el.getBoundingClientRect().top), page.locator(".pc-topbar").evaluate(el => el.getBoundingClientRect().bottom)]);
    expect(top).toBeGreaterThanOrEqual(bar);
    expect(close).toBeGreaterThanOrEqual(top);
    // The covered page is inert: clicks beside the column land on the sheet, and Tab never reaches the page.
    await page.waitForFunction(() => (document.querySelector(".pc-work") as HTMLElement).inert);
    const hit = await page.evaluate(() => { const r = document.querySelector(".pc-aurora__column")!.getBoundingClientRect(); const el = document.elementFromPoint(r.left - 40, r.top + r.height / 2); return !!el && !!el.closest(".pc-aurora"); });
    expect(hit).toBe(true);
    for (let i = 0; i < 12; i++) {
      await page.keyboard.press("Tab");
      expect(await page.evaluate(() => !!document.activeElement?.closest(".pc-work"))).toBe(false);
    }
    await restore.click();
    await page.waitForFunction(h => Math.round(document.querySelector(".pc-aurora")!.getBoundingClientRect().height) === Math.round(h), before);
    await page.waitForFunction(() => !(document.querySelector(".pc-work") as HTMLElement).inert);
  } finally { await browser.close(); }
}, 20_000);

async function buildSettings() {
  const result = await Bun.build({ entrypoints: ["test/fixtures/app-assistant-settings-browser.tsx"], target: "browser", splitting: false });
  expect(result.success).toBe(true);
  const css = [generateTokensCss(readTokens("app/src/ds")), ...await Promise.all(["app/src/ds/components.css", "app/src/ds/feedback.css", "app/src/styles.css", "app/src/screens/settings/settings.css", "app/src/shell/assistant/assistant.css"].map(path => Bun.file(path).text()))].join("\n");
  return { source: await result.outputs[0]!.text(), css };
}
async function openSettings(page: Page, built: { source: string; css: string }, search = "") {
  await page.route("http://pacer.test/**", route => route.fulfill({ contentType: "text/html", body: '<!doctype html><title>assistant settings</title><div id="app"></div>' }));
  await page.goto(`http://pacer.test/${search}`);
  await page.evaluate(css => { document.head.insertAdjacentHTML("beforeend", `<style>${css}</style>`); }, built.css);
  await page.evaluate(async code => { const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" })); await import(url); URL.revokeObjectURL(url); }, built.source);
  await page.getByRole("region", { name: "Assistant" }).waitFor();
}

browserTest("settings_assistant_maps_check_reasons_confirms_executor_and_varies_read_card", async () => {
  const built = await buildSettings();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await openSettings(page, built);
    const row = (key: string) => page.locator(`[data-place="${key}"]`), reads = "Counts, attention items, the pacing mode and whether delegation is paused.";
    await row("pacer:localmodel").waitFor();
    // Nothing chosen: pacer's own tools are described, and there is nothing to turn off.
    await page.getByText(reads).waitFor();
    expect(await page.getByRole("button", { name: "Turn off the assistant" }).count()).toBe(0);
    // An unchecked agent: plain copy, the raw reason behind technical details, and the check instead of a new chat.
    await row("executor:oc").getByText("Check needed").waitFor();
    await row("executor:oc").getByText("Not checked yet.").waitFor();
    expect(await page.getByText("oc has not passed the ask-mode check yet.", { exact: true }).isVisible()).toBe(false);
    await row("executor:oc").getByText("Technical details").click();
    expect(await page.getByText("oc has not passed the ask-mode check yet.", { exact: true }).isVisible()).toBe(true);
    await row("executor:oc").getByRole("button", { name: /^Run check/ }).click();
    const start = row("executor:oc").getByRole("button", { name: /^New chat here/ });
    await start.waitFor();
    expect(await page.evaluate(() => (window as any).selftestCalls)).toEqual([{ account: "oc" }]);
    // Choosing an agent CLI after pacer's agent asks for a distinct confirmation; cancelling saves nothing.
    await start.click();
    const dialog = page.getByRole("dialog");
    await dialog.waitFor();
    expect(await dialog.getByRole("heading").textContent()).toBe("Answer through OpenCode?");
    expect(await dialog.textContent()).toContain("it may use only pacer's read tools");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await page.waitForFunction(() => !document.querySelector("dialog[open]"));
    expect(await page.evaluate(() => (window as any).settingsCalls.length)).toBe(0);
    await page.waitForFunction(() => (document.activeElement as HTMLElement | null)?.textContent === "New chat here");
    await start.click();
    await dialog.getByRole("button", { name: "Use OpenCode", exact: true }).click();
    await row("executor:oc").getByText("In use").waitFor();
    expect(await page.evaluate(() => (window as any).settingsCalls.at(-1))).toMatchObject({ account: "oc", backend: "executor", runner: null });
    // It asks the shell for a new chat, and the reads card follows the agent in use.
    expect(await page.evaluate(() => (window as any).entryRequests)).toEqual([{ newConversation: true }]);
    await page.getByText("The agent CLI reaches these only through pacer's tools.").waitFor();
    await row("executor:claude-digest").getByRole("button", { name: /^New chat here/ }).click();
    await page.getByText("The agent answers from pacer's summary only.").waitFor();
    expect(await page.getByText(reads).count()).toBe(0);
    // The limits save alone, and only themselves; the place stays.
    await page.getByLabel("Questions per day").fill("7");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await page.getByText("Saved.").waitFor();
    expect(await page.evaluate(() => (window as any).settingsCalls.at(-1))).toEqual({ limits: { turnsPerDay: 7 }, expect_rev: 4 });
    // The model list is the agent's own.
    await page.getByLabel("Model", { exact: true }).click();
    await page.getByRole("option", { name: "Sonnet" }).click();
    await page.waitForFunction(() => (window as any).settingsCalls.at(-1).model === "sonnet");
    await page.getByRole("button", { name: "Turn off the assistant" }).click();
    await page.getByText("The assistant is off.").waitFor();
    // Its button is gone: focus is on what it did.
    await page.waitForFunction(() => document.activeElement?.textContent === "The assistant is off.");
    expect(await page.evaluate(() => (window as any).settingsCalls.at(-1))).toMatchObject({ account: null });
  } finally { await browser.close(); }
}, 30_000);

browserTest("settings_assistant_skips_confirm_when_executor_already_saved", async () => {
  const built = await buildSettings();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await openSettings(page, built, "?already-executor");
    // What the page says about choosing is what it does: no summary is offered here, and the new chat is empty.
    await page.getByText("Choosing another place here starts a new, empty chat there").waitFor();
    await page.getByText("To take a summary of one along, choose the place from that chat instead.").waitFor({ timeout: 2000 });
    await page.locator('[data-place="executor:claude-digest"]').getByRole("button", { name: /^New chat here/ }).click();
    await page.locator('[data-place="executor:claude-digest"]').getByText("In use").waitFor();
    expect(await page.getByRole("group", { name: /along/ }).count()).toBe(0);
    expect(await page.evaluate(() => (window as any).entryRequests)).toEqual([{ newConversation: true }]);
    expect(await page.locator("dialog[open]").count()).toBe(0);
    expect(await page.evaluate(() => (window as any).settingsCalls.at(-1))).toMatchObject({ account: "claude-digest", backend: "executor" });
    // An agent without a model list of its own keeps the choice of the runner it is set up with.
    await page.locator('[data-place="executor:oc"]').getByRole("button", { name: /^New chat here/ }).click();
    await page.getByLabel("Agent setup").click();
    await page.getByRole("option", { name: /opencode#oc/ }).click();
    await page.waitForFunction(() => (window as any).settingsCalls.at(-1).runner === "opencode#oc");
  } finally { await browser.close(); }
}, 20_000);

browserTest("sheet_setup_confirms_executor_and_escape_closes_dialog_only", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?unconfigured&executors");
    await page.getByRole("button", { name: "Open assistant" }).waitFor();
    await page.keyboard.press("Meta+j");
    await focused(page, "[data-assistant-setup]");
    // Each row says what its agent declares; the CLI is named once (UI-15).
    await page.locator('[data-place="executor:oc"]').waitFor();
    expect(await page.locator('[data-place="executor:oc"]').getByText("Live tools", { exact: true }).count()).toBe(1);
    expect(await page.locator('[data-place="executor:claude-digest"]').getByText("Answers from a summary only", { exact: true }).count()).toBe(1);
    expect(await page.locator('[data-place="executor:oc"]').getByText("OpenCode", { exact: true }).count()).toBe(1);
    // Digest-only ready row: trust dialog says summary-only and names Claude Code.
    await page.getByRole("button", { name: "New chat here: Claude Code, Claude digest" }).click();
    const digestDialog = page.getByRole("dialog");
    await digestDialog.waitFor();
    expect(await digestDialog.getByRole("heading").textContent()).toBe("Answer through Claude Code?");
    expect(await digestDialog.textContent()).toContain("answers from pacer's summary only");
    expect(await digestDialog.textContent()).not.toContain("it may use only pacer's read tools");
    await digestDialog.getByRole("button", { name: "Cancel" }).click();
    await page.waitForFunction(() => !document.querySelector("dialog[open]"));
    const use = page.getByRole("button", { name: "New chat here: OpenCode, Local model" });
    await use.click();
    const dialog = page.getByRole("dialog");
    await dialog.waitFor();
    expect(await dialog.getByRole("heading").textContent()).toBe("Answer through OpenCode?");
    expect(await dialog.textContent()).toContain("it may use only pacer's read tools");
    // Escape dismisses only the confirm; the sheet stays open and nothing is saved.
    await page.keyboard.press("Escape");
    await page.waitForFunction(() => !document.querySelector("dialog[open]"));
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open");
    expect(await page.evaluate(() => (window as any).settingsCalls.length)).toBe(0);
    await page.waitForFunction(() => (document.activeElement as HTMLElement | null)?.getAttribute("aria-label")?.startsWith("New chat here: OpenCode") === true);
    // Cancel path
    await use.click();
    await page.getByRole("dialog").getByRole("button", { name: "Cancel" }).click();
    await page.waitForFunction(() => !document.querySelector("dialog[open]"));
    expect(await page.evaluate(() => (window as any).settingsCalls.length)).toBe(0);
    // Accept path persists the executor backend.
    await use.click();
    await page.getByRole("dialog").getByRole("button", { name: "Use OpenCode", exact: true }).click();
    await page.waitForFunction(() => (window as any).settingsCalls.length === 1);
    expect(await page.evaluate(() => (window as any).settingsCalls[0])).toMatchObject({ account: "oc", backend: "executor" });
  } finally { await browser.close(); }
}, 30_000);

browserTest("sheet_unavailable_maps_ask_mode_reason_into_disclosure", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?unavailable-ask");
    await page.getByRole("button", { name: "Open assistant" }).waitFor();
    await page.keyboard.press("Meta+j");
    await focused(page, "[data-assistant-refusal]");
    await page.getByText("The ask-mode check failed.").waitFor();
    expect(await page.getByText("a tool other than pacer's ran: bash", { exact: false }).isVisible()).toBe(false);
    await page.getByText("Technical details").click();
    expect(await page.getByText("a tool other than pacer's ran: bash", { exact: false }).isVisible()).toBe(true);
  } finally { await browser.close(); }
}, 30_000);

browserTest("sheet_unavailable_maps_auth_failure_to_signed_in_copy", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?unavailable-auth");
    await page.getByRole("button", { name: "Open assistant" }).waitFor();
    await page.keyboard.press("Meta+j");
    await focused(page, "[data-assistant-refusal]");
    await page.getByText("Claude Code isn't signed in for this account. Sign in again, then check again.").waitFor();
    expect(await page.getByText("Failed to authenticate: this login reached its time limit", { exact: false }).isVisible()).toBe(false);
    await page.getByText("Technical details").click();
    expect(await page.getByText("Failed to authenticate: this login reached its time limit", { exact: false }).isVisible()).toBe(true);
  } finally { await browser.close(); }
}, 30_000);

browserTest("settings_assistant_shows_auth_failure_from_selftest", async () => {
  const built = await buildSettings();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await openSettings(page, built, "?auth-fail");
    const plain = "Claude Code isn't signed in for this account. Sign in again, then check again.";
    await page.getByText(plain).waitFor();
    await page.locator('[data-place="executor:claude-auth"]').getByRole("button", { name: /^Run check/ }).click();
    const failed = page.getByRole("alert").filter({ hasText: "The ask-mode check did not pass" });
    await failed.waitFor();
    expect(await failed.getByText(plain).isVisible()).toBe(true);
    // Raw reason stays inside the closed disclosure until opened.
    expect(await failed.locator("code").isVisible()).toBe(false);
    await failed.getByText("Technical details").click();
    expect(await failed.getByText("Failed to authenticate: this login reached its time limit", { exact: false }).isVisible()).toBe(true);
    expect(await page.evaluate(() => (window as any).selftestCalls)).toEqual([{ account: "claude-auth" }]);
  } finally { await browser.close(); }
}, 30_000);

browserTest("sheet_setup_shows_auth_failure_from_selftest", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?unconfigured&executors&auth-fail");
    await page.getByRole("button", { name: "Open assistant" }).waitFor();
    await page.keyboard.press("Meta+j");
    await focused(page, "[data-assistant-setup]");
    await page.getByRole("button", { name: "Run check: OpenCode, Unchecked" }).click();
    const failed = page.getByRole("alert").filter({ hasText: "The ask-mode check did not pass" });
    await failed.waitFor();
    expect(await failed.getByText("Unchecked: OpenCode isn't signed in for this account. Sign in again, then check again.").isVisible()).toBe(true);
    expect(await failed.locator("code").isVisible()).toBe(false);
    await failed.getByText("Technical details").click();
    expect(await failed.getByText("Failed to authenticate: this login reached its time limit", { exact: false }).isVisible()).toBe(true);
  } finally { await browser.close(); }
}, 30_000);

// Follow-ups queued while the assistant answers (`?hold`: a turn runs until the page finishes it).
const queueCards = (page: Page) => page.getByRole("region", { name: "Queued follow-ups" });
const askedTexts = (page: Page) => page.evaluate(() => (window as any).asked.map((a: any) => a.text));
const finish = (page: Page, id: string, state = "done") => page.evaluate(([turn, as]) => (window as any).finishTurn(turn, as), [id, state]);
const queueUp = async (page: Page, text: string) => { await page.locator('input[aria-label="Ask pacer"]').fill(text); await page.keyboard.press("Enter"); };
/** Opens the sheet, asks one question and leaves its turn running. */
async function startRunning(page: Page, built: { source: string; css: string }, search = "?hold", first = "What needs me today?") {
  await open(page, built, search);
  await openSheet(page);
  await ask(page, first);
  await page.getByRole("button", { name: "Stop answer" }).waitFor();
}

browserTest("assistant_queues_a_follow_up_while_a_turn_runs_and_sends_it_once_when_the_answer_ends", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    // Stop and queueing are both reachable while the turn runs, and the draft is kept until Enter.
    await expect(page.getByRole("button", { name: "Queue follow-up" }).isDisabled()).resolves.toBe(true);
    await queueUp(page, "Then compare this week with last week.");
    const cards = queueCards(page);
    await cards.getByText("Queued · sends when this answer finishes").waitFor();
    await expect(cards.getByText("Then compare this week with last week.").isVisible()).resolves.toBe(true);
    expect(await page.locator('input[aria-label="Ask pacer"]').inputValue()).toBe("");
    expect(await announced(page)).toContain("Then compare this week with last week.");
    expect(await askedTexts(page)).toEqual(["What needs me today?"]);
    expect(await page.evaluate(() => sessionStorage.getItem("pacer.assistant.queue.v1"))).toContain("Then compare this week");
    await finish(page, "turn-1");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    // The queued text is asked once, in the same chat, and its card is gone.
    await page.waitForTimeout(700);
    expect(await askedTexts(page)).toEqual(["What needs me today?", "Then compare this week with last week."]);
    expect(await page.evaluate(() => (window as any).asked[1].conversationId)).toBe("conv-1");
    await cards.waitFor({ state: "detached" });
    expect(await page.evaluate(() => sessionStorage.getItem("pacer.assistant.queue.v1"))).toBe("{}");
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_queue_removes_a_card_refuses_a_sixth_and_keeps_the_draft", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    for (let n = 1; n <= 5; n++) await queueUp(page, `follow-up ${n}`);
    const cards = queueCards(page);
    await expect(cards.getByRole("listitem").count()).resolves.toBe(5);
    await queueUp(page, "follow-up 6");
    await page.getByText("Five follow-ups are already waiting.").waitFor();
    expect(await page.locator('input[aria-label="Ask pacer"]').inputValue()).toBe("follow-up 6");
    await expect(cards.getByRole("listitem").count()).resolves.toBe(5);
    await cards.getByRole("listitem").nth(1).getByRole("button", { name: "Remove" }).click();
    await expect(cards.getByRole("listitem").count()).resolves.toBe(4);
    expect(await cards.textContent()).not.toContain("follow-up 2");
    await focused(page, 'input[aria-label="Ask pacer"]');
    // With room again the kept draft queues, and the card order is the typing order.
    await page.keyboard.press("Enter");
    expect((await cards.getByRole("listitem").allTextContents()).map(t => /follow-up \d/.exec(t)![0])).toEqual(["follow-up 1", "follow-up 3", "follow-up 4", "follow-up 5", "follow-up 6"]);
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_queue_survives_a_reload_and_sends_after_the_resumed_turn_ends", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?hold&running");
    await openSheet(page);
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "after the reload");
    await queueCards(page).getByText("after the reload").waitFor();
    // Reload: the tab keeps its session storage, the page starts again and follows the same running turn.
    await open(page, built, "?hold&running&reloaded");
    await openSheet(page);
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueCards(page).getByText("after the reload").waitFor();
    expect(await askedTexts(page)).toEqual([]);
    await finish(page, "turn-run");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    await page.waitForTimeout(700);
    expect(await askedTexts(page)).toEqual(["after the reload"]);
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_send_now_stops_the_turn_waits_for_it_to_settle_then_asks_once_even_when_it_ends_by_itself", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "second question");
    await queueUp(page, "third question");
    await queueCards(page).getByRole("listitem").first().getByRole("button", { name: "Send now" }).click();
    // The service refuses a question while a turn runs, so the ask can only succeed after the cancelled turn settled.
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await page.evaluate(() => (window as any).cancelled)).toEqual(["turn-1"]);
    expect(await askedTexts(page)).toEqual(["What needs me today?", "second question"]);
    expect(await page.evaluate(() => (window as any).askAttempts.map((a: any) => a.text))).toEqual(["What needs me today?", "second question"]);
    // Stopping by hand does not send the next one on its own.
    await page.waitForTimeout(500);
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    expect(await queueCards(page).getByRole("listitem").count()).toBe(1);
    await page.close();
  } finally { await browser.close(); }

  const second = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    // Racing the natural end: the turn finishes in the same moment as the click.
    const page = await second.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "raced question");
    // One synchronous block: the click claims the follow-up before the end of the turn is even read.
    await page.evaluate(() => {
      [...document.querySelectorAll<HTMLButtonElement>(".pc-assistant-queue button")].find(b => b.textContent === "Send now")!.click();
      (window as any).finishTurn("turn-1", "done");
    });
    await page.waitForFunction(() => (window as any).asked.length >= 2);
    await page.waitForTimeout(900);
    expect(await page.evaluate(() => (window as any).askAttempts.map((a: any) => a.text))).toEqual(["What needs me today?", "raced question"]);
    await page.close();
  } finally { await second.close(); }
}, 60_000);

browserTest("assistant_queue_pauses_when_the_next_ask_fails_and_send_now_resumes_with_the_same_request", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "first follow-up");
    await queueUp(page, "second follow-up");
    await page.evaluate(() => { (window as any).failNextAsk = "You have used today's 50 questions."; });
    await finish(page, "turn-1");
    const cards = queueCards(page);
    await cards.getByText("You have used today's 50 questions.").waitFor();
    // The failed item is still first, the rest did not run, and nothing retries by itself.
    await page.waitForTimeout(900);
    expect((await cards.getByRole("listitem").allTextContents()).map(t => /(first|second) follow-up/.exec(t)![0])).toEqual(["first follow-up", "second follow-up"]);
    expect(await page.evaluate(() => (window as any).askAttempts.length)).toBe(2);
    await expect(cards.getByText("Queued · paused").first().isVisible()).resolves.toBe(true);
    await cards.getByRole("listitem").first().getByRole("button", { name: "Send now" }).click();
    await page.waitForFunction(() => (window as any).asked.length === 2);
    const ids = await page.evaluate(() => (window as any).askAttempts.slice(1).map((a: any) => a.requestId));
    expect(ids[0]).toBe(ids[1]);
    expect(await askedTexts(page)).toEqual(["What needs me today?", "first follow-up"]);
    // The turn it started now runs; the second follow-up waits for it.
    await cards.getByText("Queued · sends when this answer finishes").waitFor();
    expect(await cards.getByRole("listitem").count()).toBe(1);
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_stop_leaves_the_queue_paused_until_send_now", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "after you stop");
    await page.getByRole("button", { name: "Stop answer" }).click();
    await transcript(page).getByText("Stopped.").waitFor();
    await queueCards(page).getByText("Queued · paused because you stopped the answer").waitFor();
    await page.waitForTimeout(900);
    expect(await askedTexts(page)).toEqual(["What needs me today?"]);
    await queueCards(page).getByRole("button", { name: "Send now" }).click();
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await askedTexts(page)).toEqual(["What needs me today?", "after you stop"]);
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_queue_waits_for_a_proposal_to_be_answered_and_stays_visible_beside_it", async () => {
  const built = await build();
  for (const way of ["Reply instead", "Dismiss"]) {
    const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      await startRunning(page, built, "?hold", "please retry the failed task");
      await queueUp(page, "and one more thing");
      await finish(page, "turn-1");
      const prompt = page.getByRole("region", { name: "Retry task" });
      await prompt.waitFor();
      // The prompt owns the composer slot; the queue card stays in view and nothing is sent.
      await queueCards(page).getByText("Queued · sends after you answer the proposal").waitFor();
      await page.waitForTimeout(900);
      expect(await askedTexts(page)).toEqual(["please retry the failed task"]);
      await prompt.getByRole("button", { name: way, exact: true }).click();
      await page.waitForFunction(() => (window as any).asked.length === 2);
      expect(await askedTexts(page)).toEqual(["please retry the failed task", "and one more thing"]);
      await page.close();
    } finally { await browser.close(); }
  }
}, 60_000);

browserTest("assistant_queue_is_never_sent_into_another_chat", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "belongs to the first chat");
    await queueCards(page).waitFor();
    // The menu hides "New conversation" while a turn runs; the command menu's request starts one anyway.
    await page.evaluate(() => (window as any).assistantEntry.ask({ newConversation: true }));
    await queueCards(page).waitFor({ state: "detached" });
    await finish(page, "turn-1");
    await page.locator('input[aria-label="Ask pacer"]').fill("a new chat question");
    await page.keyboard.press("Enter");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "belongs to the second chat");
    await finish(page, "turn-2");
    await page.waitForFunction(() => (window as any).asked.length === 3);
    await page.waitForTimeout(700);
    const asked = await page.evaluate(() => (window as any).asked.map((a: any) => [a.text, a.conversationId]));
    expect(asked).toEqual([["What needs me today?", undefined], ["a new chat question", undefined], ["belongs to the second chat", "conv-2"]]);
    // The first chat's follow-up still waits there, unsent.
    expect(await page.evaluate(() => JSON.parse(sessionStorage.getItem("pacer.assistant.queue.v1")!))).toEqual({ "conv-1": [expect.objectContaining({ text: "belongs to the first chat" })] });
    await page.close();
  } finally { await browser.close(); }
}, 60_000);

browserTest("assistant_queue_tolerates_broken_storage_and_keeps_escape_and_the_shortcut", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await page.addInitScript(() => { try { sessionStorage.setItem("pacer.assistant.queue.v1", "{not json"); } catch { /* unavailable */ } });
    await startRunning(page, built);
    await queueUp(page, "works with junk in storage");
    await queueCards(page).getByText("works with junk in storage").waitFor();
    await page.keyboard.press("Escape");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
    await page.keyboard.press("Meta+j");
    await focused(page, 'input[aria-label="Ask pacer"]');
    await queueCards(page).getByText("works with junk in storage").waitFor();
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_queue_cards_fit_phone_width_with_touch_sized_controls", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 375, height: 780 } });
    await startRunning(page, built);
    await queueUp(page, "Then compare this week with last week, and list every task that needs me before noon tomorrow.");
    const cards = queueCards(page);
    await cards.waitFor();
    expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth)).toBe(true);
    const box = (await cards.boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(375);
    for (const name of ["Send now", "Remove", "Stop answer", "Queue follow-up"]) {
      const button = (await page.getByRole("button", { name, exact: true }).first().boundingBox())!;
      expect(button.height, name).toBeGreaterThanOrEqual(36);
    }
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

const seed = (page: Page, chats: Record<string, unknown[]>) => page.addInitScript(value => { try { sessionStorage.setItem("pacer.assistant.queue.v1", JSON.stringify(value)); } catch { /* unavailable */ } }, chats);

browserTest("assistant_queued_follow_up_is_asked_with_the_scope_it_was_queued_with_and_old_items_still_send", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await seed(page, { "conv-1": [{ id: "q-a", text: "with its own scope", scope: { kind: "dispatch", days: 30 } }, { id: "q-b", text: "from before scopes were kept" }] });
    await open(page, built, "?hold&running");
    await openSheet(page);
    await queueCards(page).getByText("with its own scope").waitFor();
    await finish(page, "turn-run");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await page.evaluate(() => (window as any).asked[0].scope)).toEqual({ kind: "dispatch", days: 30 });
    await finish(page, "turn-1");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await page.evaluate(() => (window as any).asked[1].scope)).toEqual({ kind: "dispatch", days: 7 });
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_item_marked_sending_before_a_reload_never_sends_by_itself", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "slow to be taken");
    await page.evaluate(() => { (window as any).askDelay = 1500; });
    await finish(page, "turn-1");
    // The mark is written before the ask leaves.
    await page.waitForFunction(() => /"sending":true/.test(sessionStorage.getItem("pacer.assistant.queue.v1") ?? ""));
    await page.close();
    const again = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await seed(again, { "conv-1": [{ id: "q-s", text: "may have gone", sending: true }, { id: "q-t", text: "behind it" }] });
    await open(again, built, "?hold&running");
    await openSheet(again);
    await again.getByRole("button", { name: "Stop answer" }).waitFor();
    await finish(again, "turn-run");
    const cards = queueCards(again);
    await cards.getByText("Queued · may already have been sent").waitFor();
    await again.waitForTimeout(900);
    expect(await askedTexts(again)).toEqual([]);
    await expect(cards.getByRole("listitem").first().getByRole("button", { name: "Send now" }).isEnabled()).resolves.toBe(true);
    await expect(cards.getByRole("listitem").first().getByRole("button", { name: "Remove" }).isEnabled()).resolves.toBe(true);
    await cards.getByRole("listitem").first().getByRole("button", { name: "Send now" }).click();
    await again.waitForFunction(() => (window as any).asked.length === 1);
    expect(await askedTexts(again)).toEqual(["may have gone"]);
    await again.close();
  } finally { await browser.close(); }
}, 60_000);

browserTest("assistant_idle_queue_after_a_reload_says_to_press_send_now", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await seed(page, { "conv-1": [{ id: "q-i", text: "left from before" }] });
    await open(page, built, "?hold&history");
    await openSheet(page);
    await queueCards(page).getByText("Queued · press Send now").waitFor();
    await page.waitForTimeout(700);
    expect(await askedTexts(page)).toEqual([]);
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_a_stop_in_one_chat_does_not_hold_the_queue_of_the_next", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await page.getByRole("button", { name: "Stop answer" }).click();
    await transcript(page).getByText("Stopped.").waitFor();
    await page.evaluate(() => (window as any).assistantEntry.ask({ newConversation: true }));
    await page.locator('input[aria-label="Ask pacer"]').fill("second chat");
    await page.keyboard.press("Enter");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "queued in the second chat");
    await finish(page, "turn-2");
    await page.waitForFunction(() => (window as any).asked.length === 3);
    expect(await askedTexts(page)).toEqual(["What needs me today?", "second chat", "queued in the second chat"]);
    await page.close();
  } finally { await browser.close(); }
}, 50_000);

browserTest("assistant_stop_on_a_turn_that_already_ended_does_not_hold_the_queue", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "after a late stop");
    await page.evaluate(() => { (window as any).cancelResult = { cancelled: false }; });
    await page.getByRole("button", { name: "Stop answer" }).click();
    await page.waitForFunction(() => (window as any).cancelled.length === 1);
    await finish(page, "turn-1");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await askedTexts(page)).toEqual(["What needs me today?", "after a late stop"]);
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_failed_ask_shows_its_error_on_that_item_and_moves_it_to_the_head", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "first in line");
    await queueUp(page, "second in line");
    await page.evaluate(() => { (window as any).failNextAsk = "Refused for now."; });
    await queueCards(page).getByRole("listitem").nth(1).getByRole("button", { name: "Send now" }).click();
    const items = queueCards(page).getByRole("listitem");
    await items.first().getByText("Could not send: Refused for now.").waitFor();
    expect(await items.first().textContent()).toContain("second in line");
    expect(await items.nth(1).textContent()).toContain("first in line");
    expect(await items.nth(1).textContent()).not.toContain("Refused");
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_send_now_is_disabled_while_another_follow_up_is_being_sent", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await startRunning(page, built);
    await queueUp(page, "going out");
    await queueUp(page, "waiting");
    await page.evaluate(() => { (window as any).askDelay = 1000; });
    await finish(page, "turn-1");
    const buttons = queueCards(page).getByRole("button", { name: "Send now" });
    await page.waitForFunction(() => [...document.querySelectorAll<HTMLButtonElement>(".pc-assistant-queue button")].filter(b => b.textContent === "Send now").every(b => b.disabled));
    await expect(buttons.last().getAttribute("title")).resolves.toContain("being sent");
    await page.close();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_queue_screenshots", async () => {
  const dir = process.env.PACER_SHOTS_DIR;
  if (!dir) return;
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const [name, viewport] of [["desktop", { width: 1440, height: 900 }], ["narrow", { width: 375, height: 780 }]] as const) {
      for (const scheme of ["light", "dark"] as const) {
        const page = await browser.newPage({ viewport, colorScheme: scheme });
        await startRunning(page, built);
        await queueUp(page, "Then compare this week with last week.");
        await queueUp(page, "And which account is closest to its limit?");
        await queueCards(page).waitFor();
        await page.waitForTimeout(400);
        await page.screenshot({ path: `${dir}/queue-${name}-${scheme}.png` });
        await page.close();
      }
    }
  } finally { await browser.close(); }
}, 90_000);

/** Whether every button of the open prompt is on screen and not covered, whatever the conversation above it. */
const promptReachable = (page: Page) => page.evaluate(() => {
  const prompt = document.querySelector("[data-assistant-prompt]") as HTMLElement | null;
  if (!prompt) return { ok: false, why: "no prompt" };
  const box = prompt.getBoundingClientRect();
  const bad: string[] = [];
  if (box.bottom > innerHeight + 0.5 || box.top < -0.5) bad.push(`prompt ${Math.round(box.top)}-${Math.round(box.bottom)} of ${innerHeight}`);
  for (const button of prompt.querySelectorAll<HTMLElement>(".pc-assistant-prompt__actions button")) {
    const r = button.getBoundingClientRect(), hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
    if (r.bottom > innerHeight + 0.5 || r.right > innerWidth + 0.5 || !hit || !button.contains(hit)) bad.push(`${button.textContent} ${Math.round(r.top)}-${Math.round(r.bottom)}`);
  }
  return { ok: bad.length === 0, why: bad.join("; ") };
});

browserTest("assistant_keeps_a_proposals_buttons_in_view_under_a_long_conversation_on_every_screen", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const [width, height, search] of [[1440, 900, "?tools&bigtool"], [1280, 720, "?tools&bigtool&two&longwhy"], [375, 667, "?tools&bigtool&two&longwhy"], [1440, 900, "?tools&bigtool&longwhy&facts"]] as const) {
      const page = await browser.newPage({ viewport: { width, height } });
      await open(page, built, search);
      await openSheet(page);
      await page.getByRole("button", { name: "What needs me today?" }).click();
      const run = transcript(page).getByRole("button", { name: /Checked|Read|Reading/ }).first();
      await run.waitFor();
      if (await run.getAttribute("aria-expanded") !== "true") await run.click();
      await transcript(page).getByRole("button", { name: /Read 3 tasks/ }).click();
      await page.locator('input[aria-label="Ask pacer"]').click();
      await ask(page);
      await page.locator("[data-assistant-prompt]").waitFor();
      expect(await promptReachable(page), `${width}x${height} ${search}`).toMatchObject({ ok: true });
      // A long note of the user's own: the field grows, the buttons stay.
      await page.getByLabel("Feedback for the new attempt").fill("a long line of feedback ".repeat(80));
      expect(await promptReachable(page), `${width}x${height} typed`).toMatchObject({ ok: true });
      await page.close();
    }
  } finally { await browser.close(); }
}, 60_000);

browserTest("assistant_keeps_a_proposals_buttons_in_view_with_a_queued_follow_up_above_it", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const [width, height] of [[1440, 900], [1280, 720], [375, 667]] as const) {
      const page = await browser.newPage({ viewport: { width, height } });
      await open(page, built, "?hold&bigtool&longwhy&two");
      await openSheet(page);
      await ask(page, "please retry the failed task");
      await page.getByRole("button", { name: "Stop answer" }).waitFor();
      // Each follow-up is waited for before the next, so a slow machine cannot race the form.
      await queueUp(page, "and then check usage");
      await queueCards(page).getByText("and then check usage").waitFor();
      await queueUp(page, "and the budget too");
      await queueCards(page).getByText("and the budget too").waitFor();
      await finish(page, "turn-1");
      await page.getByRole("region", { name: "Retry task" }).waitFor();
      expect(await queueCards(page).count(), `${width}x${height} queue card`).toBeGreaterThan(0);
      // The layout settles over a few frames after the prompt appears: give it time to, then say what it was if it never does.
      for (let n = 0; n < 50 && !(await promptReachable(page)).ok; n++) await page.waitForTimeout(100);
      expect(await promptReachable(page), `${width}x${height}`).toMatchObject({ ok: true });
      await page.close();
    }
  } finally { await browser.close(); }
}, 60_000);

// D3: a key pressed the moment the launcher is on screen (before the browser has run the page's deferred effects) was lost.
browserTest("assistant_shortcut_pressed_the_moment_the_launcher_appears_opens_the_sheet_and_focuses_the_composer", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const [key, modifiers] of [["j", { metaKey: true }], ["j", { ctrlKey: true }]] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      await page.route("http://pacer.test/**", route => route.fulfill({ contentType: "text/html", body: '<!doctype html><title>assistant</title><div id="app"></div>' }));
      await page.goto("http://pacer.test/#/dispatch");
      await page.evaluate(css => { document.head.insertAdjacentHTML("beforeend", `<style>${css}</style>`); }, built.css);
      // A mutation observer runs right after the commit that draws the launcher, before any deferred effect.
      await page.evaluate(init => {
        const seen = new MutationObserver(() => {
          if (!document.querySelector(".pc-aurora-launcher")) return;
          seen.disconnect();
          window.dispatchEvent(new KeyboardEvent("keydown", { key: "j", bubbles: true, cancelable: true, ...init }));
          (window as any).pressedAtLauncher = true;
        });
        seen.observe(document.body, { childList: true, subtree: true });
      }, modifiers);
      await page.evaluate(async code => { const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" })); await import(url); URL.revokeObjectURL(url); }, built.source);
      await page.waitForFunction(() => (window as any).pressedAtLauncher === true);
      await focused(page, 'input[aria-label="Ask pacer"]');
      await page.close();
    }
  } finally { await browser.close(); }
}, 30_000);

// N1: a press during the settle wait must not make the next click without pointer events (assistive technology) do nothing.
browserTest("assistant_a_click_without_a_press_after_the_settle_wait_works_the_first_time_even_after_an_early_press", async () => {
  await inSheet("", async page => {
    await ask(page);
    const retry = page.getByRole("button", { name: "Retry", exact: true });
    await retry.waitFor();
    // Early, on the card but not on a button (its text, or a press that ends elsewhere): nothing to ignore, and it restarts the wait.
    const title = (await page.locator(".pc-assistant-prompt h2").boundingBox())!;
    await page.mouse.click(title.x + 4, title.y + title.height / 2);
    expect(await ranOps(page)).toEqual([]);
    await page.waitForTimeout(900);
    // Assistive technology: a click with no pointer events.
    await page.evaluate(() => (document.querySelector(".pc-assistant-prompt__actions .pc-btn--primary") as HTMLElement).click());
    await page.waitForFunction(() => (window as any).recorded.some((r: any) => r.op === "dispatch.retry"), undefined, { timeout: 2000 });
    expect(await ranOps(page)).toEqual(["dispatch.retry"]);
  });
  // A press still held when the wait ends is early too: its release must not answer the prompt.
  await inSheet("", async page => {
    await ask(page);
    const retry = page.getByRole("button", { name: "Retry", exact: true });
    await retry.waitFor();
    const box = (await retry.boundingBox())!;
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    await page.waitForTimeout(900);
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect(await ranOps(page)).toEqual([]);
  });
}, 30_000);

// N2, N3: a receipt's pill is level with its text, receipts have the board's border, and live work has a spinner and one box.
browserTest("assistant_receipt_pill_is_level_with_its_text_and_live_work_is_boxed_with_a_spinner", async () => {
  await inSheet("?live", async page => {
    await page.getByRole("button", { name: "What needs me today?" }).click();
    const log = transcript(page);
    await log.getByText("Reading pacer").waitFor();
    const live = await log.evaluate(el => {
      const lines = el.querySelector(".pc-assistant-run__lines") as HTMLElement;
      return { spinner: !!el.querySelector(".pc-assistant-run__spinner[aria-hidden=true]"), border: getComputedStyle(lines).borderTopWidth, rows: lines.children.length };
    });
    expect(live).toEqual({ spinner: true, border: "1px", rows: 3 });
  });
  await inSheet("", async page => {
    await ask(page);
    await page.getByRole("button", { name: "Retry", exact: true }).waitFor();
    await page.waitForTimeout(800);
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    const receipt = transcript(page).locator(".pc-assistant-receipt");
    await receipt.getByText("Done", { exact: true }).waitFor();
    const level = await receipt.evaluate(el => {
      const mid = (node: Element) => { const r = node.getBoundingClientRect(); return r.top + r.height / 2; };
      return { drift: Math.abs(mid(el.querySelector(".pc-pill")!) - mid(el.querySelector(".pc-assistant-receipt__title")!)), border: getComputedStyle(el).borderTopWidth };
    });
    expect(level.border).toBe("1px");
    expect(level.drift).toBeLessThan(1.5);
  });
}, 30_000);

/** For each control, with keyboard focus: its focus ring must lie inside every scrolling or clipping ancestor, and inside its own box for rows that touch their neighbours. */
const ringProblems = (page: Page, selectors: string[]) => page.evaluate(async list => {
  const out: string[] = [];
  for (const selector of list) {
    for (const el of Array.from(document.querySelectorAll<HTMLElement>(selector))) {
      el.focus({ preventScroll: true });
      if (!el.matches(":focus-visible")) { out.push(`${selector}: not focus-visible`); continue; }
      const style = getComputedStyle(el), grow = (parseFloat(style.outlineOffset) || 0) + (parseFloat(style.outlineWidth) || 0), r = el.getBoundingClientRect();
      const ring = { top: r.top - grow, left: r.left - grow, right: r.right + grow, bottom: r.bottom + grow };
      for (let up = el.parentElement; up; up = up.parentElement) {
        const o = getComputedStyle(up);
        if (o.overflowX === "visible" && o.overflowY === "visible") continue;
        const p = up.getBoundingClientRect();
        const clippedX = o.overflowX !== "visible", clippedY = o.overflowY !== "visible";
        // The scroller's own scrolled-away part is not clipping: only the sides a ring could be cut on while in view.
        if ((clippedX && (ring.left < p.left - 0.5 || ring.right > p.right + 0.5)) || (clippedY && up.scrollHeight <= up.clientHeight && (ring.top < p.top - 0.5 || ring.bottom > p.bottom + 0.5))) out.push(`${selector} "${(el.textContent ?? "").slice(0, 20)}" ring cut by ${up.className.toString().slice(0, 40)}`);
      }
      if (el.closest(".pc-assistant-run__lines") && (parseFloat(style.outlineOffset) || 0) > 0) out.push(`${selector}: ring outside its row`);
    }
  }
  return out;
}, selectors);

for (const scheme of ["light", "dark"] as const) {
  browserTest(`assistant_focus_rings_are_whole_on_live_tool_lines_and_in_the_prompt_body_${scheme}`, async () => {
    const built = await build();
    const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
    try {
      for (const search of ["?live", "?longwhy&facts"]) {
        const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, colorScheme: scheme });
        await open(page, built, search);
        await openSheet(page);
        if (search === "?live") {
          await page.getByRole("button", { name: "What needs me today?" }).click();
          await transcript(page).getByText("Reading pacer").waitFor();
          await page.keyboard.press("Shift");
          expect(await ringProblems(page, [".pc-assistant-run__lines button", ".pc-assistant-run__toggle"]), search).toEqual([]);
        } else {
          await ask(page);
          await page.locator("[data-assistant-prompt]").waitFor();
          await page.keyboard.press("Shift");
          expect(await ringProblems(page, [".pc-assistant-prompt__body input", ".pc-assistant-prompt__body textarea", ".pc-assistant-prompt__body"]), search).toEqual([]);
        }
        await page.close();
      }
    } finally { await browser.close(); }
  }, 30_000);
}

browserTest("assistant_a_tall_proposal_scrolls_to_its_end_by_keyboard_and_a_short_one_adds_no_tab_stop", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 640, height: 360 } });
    await open(page, built, "?longwhy&two");
    await openSheet(page);
    await ask(page);
    const prompt = page.locator("[data-assistant-prompt]");
    await prompt.waitFor();
    await focused(page, "[data-assistant-prompt]");
    const body = page.getByRole("region", { name: "Proposal details" });
    await body.waitFor();
    // The prompt keeps focus on arrival; one Tab reaches the scrolling part, and its keys scroll it to the end.
    await page.keyboard.press("Tab");
    await focused(page, ".pc-assistant-prompt__body");
    await page.keyboard.press("End");
    await page.waitForFunction(() => { const b = document.querySelector(".pc-assistant-prompt__body") as HTMLElement; return b.scrollTop + b.clientHeight >= b.scrollHeight - 1; });
    // The keys stay the sheet's: none reached the page's shortcuts, and the prompt is still there, unanswered.
    expect(await ranOps(page)).toEqual([]);
    expect(await prompt.count()).toBe(1);
    await page.close();
    // A short proposal in a roomy window has nothing to scroll: no extra tab stop, no extra landmark.
    const roomy = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(roomy, built, "");
    await openSheet(roomy);
    await ask(roomy);
    await roomy.locator("[data-assistant-prompt]").waitFor();
    await roomy.waitForTimeout(300);
    expect(await roomy.locator(".pc-assistant-prompt__body").evaluate(el => el.hasAttribute("tabindex"))).toBe(false);
    expect(await roomy.getByRole("region", { name: "Proposal details" }).count()).toBe(0);
    await roomy.close();
  } finally { await browser.close(); }
}, 30_000);

// Chats: the menu in the sheet and the full view at #/assistant (`?chats`, with `?hold` so a turn runs until the page ends it).
const pill = (page: Page) => page.getByRole("button", { name: /^Chats:/ });
const menu = (page: Page) => page.getByRole("dialog", { name: "Chats" });
const column = (page: Page) => page.getByRole("navigation", { name: "Chats" });
const draft = (page: Page) => page.locator('input[aria-label="Ask pacer"]');
const asks = (page: Page) => page.evaluate(() => (window as any).asked.map((a: any) => [a.text, a.conversationId]));
const streams = (page: Page) => page.evaluate(() => (window as any).streams);
async function choose(page: Page, title: string) { await pill(page).click(); await menu(page).getByRole("button", { name: title }).click(); await menu(page).waitFor({ state: "detached" }); }
async function fullView(page: Page) { await page.getByRole("button", { name: "Expand assistant" }).click(); await column(page).waitFor(); await focused(page, 'input[aria-label="Ask pacer"]'); }
async function backToSheet(page: Page) { await page.getByRole("button", { name: "Collapse assistant" }).click(); await page.getByRole("button", { name: "Expand assistant" }).waitFor(); }
/** A page with the full view open from its own address, as after a reload. */
async function inFullView(search: string, body: (page: Page) => Promise<void>, viewport = { width: 1440, height: 900 }) {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport });
    await open(page, built, search);
    await page.evaluate(() => { location.hash = "#/assistant"; });
    await page.getByRole("button", { name: "Collapse assistant" }).waitFor();
    await body(page);
  } finally { await browser.close(); }
}
const A = "Nothing needs you.", B = "Most tasks finish on Sunday.";

browserTest("assistant_chats_menu_lists_newest_first_with_marks_and_opens_the_chosen_chat", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await expect(pill(page).textContent()).resolves.toBe("What needs me today");
    await pill(page).click();
    const rows = menu(page).getByRole("listitem");
    await rows.first().waitFor();
    const texts = await rows.allTextContents();
    expect(texts.map(t => /What needs|Why reviews|Retry the/.exec(t)![0])).toEqual(["What needs", "Why reviews", "Retry the"]);
    // The mark is the vendor of the account that answered last; its name is in words, and an account now gone keeps its name.
    expect(await rows.nth(0).locator(".pc-agent-mark--opencode").count()).toBe(1);
    expect(await rows.nth(1).locator(".pc-agent-mark--claude-code").count()).toBe(1);
    expect(texts[1]).toContain("Claude Code");
    expect(texts[2]).toContain("gone-account");
    // pacer's agent on an endpoint is not OpenCode, even when OpenCode also runs on that account.
    await page.evaluate(() => { const w = window as any; w.chats[2].account = "localmodel"; w.bump(); });
    await rows.nth(2).getByText("localmodel").waitFor();
    expect(await rows.nth(2).locator(".pc-agent-mark--unknown").textContent()).toBe("LO");
    await menu(page).getByText("Kept for 30 days").waitFor();
    // The chat on screen is marked, and has focus; arrows move between chats.
    await focused(page, '[data-chat="conv-a"][aria-current="true"]');
    await page.keyboard.press("ArrowDown");
    await focused(page, '[data-chat="conv-b"]');
    await page.keyboard.press("Enter");
    await menu(page).waitFor({ state: "detached" });
    await transcript(page).getByText(B).waitFor();
    expect(await transcript(page).getByText(A).count()).toBe(0);
    await focused(page, 'input[aria-label="Ask pacer"]');
    // Escape closes the menu only, and focus returns to its button.
    await pill(page).click();
    await focused(page, '[data-chat="conv-b"]');
    await page.keyboard.press("Escape");
    await menu(page).waitFor({ state: "detached" });
    await page.waitForFunction(() => document.activeElement?.getAttribute("aria-label")?.startsWith("Chats:"));
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open");
    // New chat clears the conversation; the next question starts another one.
    await pill(page).click();
    await menu(page).getByRole("button", { name: "New chat" }).click();
    await menu(page).waitFor({ state: "detached" });
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(0);
    await expect(pill(page).textContent()).resolves.toBe("New chat");
    await focused(page, 'input[aria-label="Ask pacer"]');
    await ask(page, "a fresh question");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await asks(page)).toEqual([["a fresh question", undefined]]);
  });
}, 40_000);

browserTest("assistant_chat_list_says_when_it_is_loading_failed_or_empty", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.evaluate(() => { (window as any).chats = []; (window as any).listDelay = 600; });
    await page.evaluate(() => { location.hash = "#/assistant"; });
    await column(page).waitFor();
    await column(page).getByText("No chats yet.").waitFor();
  });
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    // A read that fails keeps the rows that were there, and says so.
    await page.evaluate(() => { (window as any).failList = true; });
    await pill(page).click();
    await menu(page).getByText("Could not load your chats").waitFor();
    await expect(menu(page).getByRole("listitem").count()).resolves.toBe(3);
    await page.evaluate(() => { (window as any).failList = false; });
    await menu(page).getByRole("button", { name: "Try again" }).click();
    await menu(page).getByText("Could not load your chats").waitFor({ state: "detached" });
    // A chat that cannot be read says so in its place and can be tried again; nothing is asked in it meanwhile.
    await page.evaluate(() => { (window as any).failConversation = "conv-b"; });
    await menu(page).getByRole("button", { name: "Why reviews" }).click();
    await page.getByText("Could not open this chat").waitFor();
    await draft(page).fill("do not lose me"); await page.keyboard.press("Enter");
    expect(await asks(page)).toEqual([]);
    await page.evaluate(() => { (window as any).failConversation = null; });
    await page.getByRole("button", { name: "Try again" }).click();
    await transcript(page).getByText(B).waitFor();
    expect(await draft(page).inputValue()).toBe("do not lose me");
  });
}, 60_000);

browserTest("assistant_full_view_shows_the_sheets_chat_and_returns_to_it", async () => {
  await inSheet("?hold&chats", async page => {
    await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
    await draft(page).fill("half a thought");
    const composer = await draft(page).elementHandle();
    await fullView(page);
    // Expanding happens in place: no change of address, and the same composer element, focused, with its draft.
    expect(await page.evaluate(() => location.hash)).toBe("#/dispatch");
    expect(await composer!.evaluate(el => el.isConnected)).toBe(true);
    await focused(page, 'input[aria-label="Ask pacer"]');
    await transcript(page).getByText(B).waitFor();
    await page.getByRole("heading", { level: 2, name: "Why reviews pile up on Mondays and what would spread them out across the rest of the working week" }).waitFor();
    expect(await draft(page).inputValue()).toBe("half a thought");
    // One face at a time: one sheet (now the full view), no launcher, one composer.
    expect(await page.locator(".pc-aurora--max").count()).toBe(1);
    expect(await page.locator(".pc-aurora-launcher").count()).toBe(0);
    await expect(draft(page).count()).resolves.toBe(1);
    // The footer keeps the + menu, context and agent: the chats and the size controls are in the header.
    expect(await page.locator(".pc-assistant-composer .pc-assistant-chats, .pc-assistant-composer .pc-aurora-controls").count()).toBe(0);
    // Escape collapses first; the next one closes.
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "Expand assistant" }).waitFor();
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open");
    await focused(page, 'input[aria-label="Ask pacer"]');
    await page.keyboard.press("Escape");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
    // Reopened, it is the size it was left at; collapsing returns the sheet with the same chat and draft.
    await page.keyboard.press("Meta+j");
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await page.locator(".pc-aurora--max").count()).toBe(0);
    await fullView(page);
    await page.keyboard.press("Meta+j");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
    await page.keyboard.press("Meta+j");
    await column(page).waitFor();
    await backToSheet(page);
    expect(await page.evaluate(() => location.hash)).toBe("#/dispatch");
    await focused(page, 'input[aria-label="Ask pacer"]');
    await transcript(page).getByText(B).waitFor();
    expect(await draft(page).inputValue()).toBe("half a thought");
    // The app's own navigation under the full view collapses it to the sheet over the new page.
    await fullView(page);
    await page.evaluate(() => { location.hash = "#/tasks"; });
    await page.getByRole("button", { name: "Expand assistant" }).waitFor();
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open");
  });
}, 50_000);

browserTest("assistant_full_view_opened_from_its_address_reads_the_newest_chat", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await expect(column(page).locator('[aria-current="true"]').getAttribute("data-chat")).resolves.toBe("conv-a");
    await expect(column(page).getByText("Older", { exact: true }).isVisible()).resolves.toBe(true);
    await focused(page, 'input[aria-label="Ask pacer"]');
    // Two columns, side by side, and nothing scrolls sideways.
    const [list, chat] = await Promise.all([column(page).boundingBox(), transcript(page).boundingBox()]);
    expect(list!.width).toBeGreaterThan(240);
    expect(chat!.x).toBeGreaterThanOrEqual(list!.x + list!.width);
    expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth)).toBe(true);
    // "Back to sheet" with nowhere to return to opens it over the home page.
    await backToSheet(page);
    await transcript(page).getByText(A).waitFor();
  });
}, 40_000);

browserTest("assistant_one_follower_and_one_sender_serve_the_sheet_and_the_full_view", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "second");
    await fullView(page);
    await page.getByText("Working", { exact: true }).waitFor();
    await queueCards(page).getByText("second").waitFor();
    await queueUp(page, "third");
    await backToSheet(page);
    await fullView(page);
    expect(await streams(page)).toEqual(["turn-1"]);
    expect(await page.evaluate(() => (window as any).aborted)).toEqual([]);
    await finish(page, "turn-1");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    await page.waitForTimeout(500);
    expect(await asks(page)).toEqual([["first", "conv-a"], ["second", "conv-a"]]);
    expect(await streams(page)).toEqual(["turn-1", "turn-2"]);
    await backToSheet(page);
    await queueCards(page).getByText("third").waitFor();
    await finish(page, "turn-2");
    await page.waitForFunction(() => (window as any).asked.length === 3);
    await page.waitForTimeout(500);
    expect((await asks(page)).map((a: string[]) => a[0])).toEqual(["first", "second", "third"]);
    expect(await streams(page)).toEqual(["turn-1", "turn-2", "turn-3"]);
  });
}, 50_000);

browserTest("assistant_an_answer_asked_in_another_window_joins_the_chat_on_screen", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await draft(page).fill("half a question");
    // The other window's turn ends: the service announces it, and this window reads the chat again.
    const other = (id: string, conv: string, text: string) => page.evaluate(([id, conv, text]) => { const w = window as any; w.texts[id!] = text; w.convOf[id!] = conv; w.finishTurn(id); w.bump(); }, [id, conv, text]);
    await page.evaluate(() => { (window as any).contexts["conv-a"] = { used: 76000, max: 200000, estimated: false }; });
    await other("turn-other", "conv-a", "asked in window two");
    await transcript(page).getByText("asked in window two", { exact: true }).waitFor();
    expect(await transcript(page).getByText(A).count()).toBe(1);
    expect(await announced(page)).toContain("Three tasks need you.");
    await expect(draft(page).inputValue()).resolves.toBe("half a question");
    await page.waitForFunction(() => document.querySelector(".pc-assistant-pill--agent")?.textContent?.includes("context 38%"), undefined, { timeout: 2000 });
    await focused(page, 'input[aria-label="Ask pacer"]');
    // Another chat's answer, or one this window has already, changes nothing here.
    await other("turn-elsewhere", "conv-b", "asked in another chat");
    await page.evaluate(() => (window as any).bump());
    await page.waitForTimeout(300);
    expect(await transcript(page).getByText("asked in another chat").count()).toBe(0);
    expect(await transcript(page).getByText("asked in window two", { exact: true }).count()).toBe(1);
    // A turn of this window's own is never shown twice.
    await draft(page).fill("");
    await ask(page, "mine");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.evaluate(() => (window as any).bump());
    await finish(page, "turn-1");
    await page.evaluate(() => (window as any).bump());
    await page.getByRole("button", { name: "Stop answer" }).waitFor({ state: "detached" });
    await page.waitForTimeout(300);
    expect(await transcript(page).getByText("mine", { exact: true }).count()).toBe(1);
    expect(await streams(page)).toEqual(["turn-1"]);
  });
}, 40_000);

browserTest("assistant_another_windows_answer_read_late_keeps_its_place_in_the_chat", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    const reads = () => page.evaluate(() => (window as any).calls.filter((c: any) => c.op === "assistant.conversation").length), before = await reads();
    // The other window's answer ends; reading it here is slow, and a question is asked here meanwhile.
    await page.evaluate(() => { const w = window as any; w.convDelay = { "conv-a": 1200 }; w.texts["turn-other"] = "asked in window two"; w.convOf["turn-other"] = "conv-a"; w.finishTurn("turn-other", "cancelled"); w.bump(); });
    await page.waitForFunction(n => (window as any).calls.filter((c: any) => c.op === "assistant.conversation").length > n, before);
    await ask(page, "mine");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.waitForTimeout(1400);
    await finish(page, "turn-1");
    await page.waitForFunction(() => document.querySelector("[data-assistant-announcer]")?.textContent?.includes("Three tasks need you."));
    await page.evaluate(() => { const w = window as any; w.convDelay = {}; w.bump(); });
    await transcript(page).getByText("asked in window two", { exact: true }).waitFor();
    // It was asked first, so it is above, and what is announced is still the newest answer.
    expect(await announced(page)).toContain("Three tasks need you.");
    const text = (await transcript(page).textContent())!, at = ["What needs me today?", "asked in window two", "mine"].map(t => text.indexOf(t));
    expect(at.every(n => n >= 0) && at[0]! < at[1]! && at[1]! < at[2]!, text).toBe(true);
  });
}, 40_000);

browserTest("assistant_switching_chats_mid_turn_detaches_and_following_resumes_on_return", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "a long one");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "waits in the first chat");
    await fullView(page);
    await column(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    expect(await page.evaluate(() => (window as any).aborted)).toEqual(["turn-1"]);
    // The other chat is quiet: no Stop, no queue, and the first says in words that it is being answered.
    expect(await page.getByRole("button", { name: "Stop answer" }).count()).toBe(0);
    await expect(queueCards(page).count()).resolves.toBe(0);
    await column(page).getByRole("listitem").filter({ hasText: "What needs me today" }).getByText("answering now").waitFor();
    // Back while it runs: followed again, with its queue.
    await column(page).getByRole("button", { name: "What needs me today" }).click();
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueCards(page).getByText("waits in the first chat").waitFor();
    expect(await streams(page)).toEqual(["turn-1", "turn-1"]);
    // Away again; it ends while nobody follows it, and nothing of it lands in the chat on screen.
    await column(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    await finish(page, "turn-1");
    await page.waitForTimeout(900);
    expect(await transcript(page).locator(".pc-aurora-msg").count()).toBe(1);
    expect(await asks(page)).toEqual([["a long one", "conv-a"]]);
    // On return the answer is there, and the follow-up it was promised goes out once, in its own chat.
    await column(page).getByRole("button", { name: "What needs me today" }).click();
    await page.waitForFunction(() => (window as any).asked.length === 2);
    await page.waitForTimeout(500);
    expect(await asks(page)).toEqual([["a long one", "conv-a"], ["waits in the first chat", "conv-a"]]);
  });
}, 60_000);

browserTest("assistant_queue_stays_paused_on_return_to_a_chat_whose_answer_failed_meanwhile", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "will fail");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "only after a good answer");
    await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
    await finish(page, "turn-1", "error");
    await choose(page, "What needs me today");
    await queueCards(page).getByText("Queued · paused because the last answer did not finish").waitFor();
    await page.waitForTimeout(500);
    expect(await asks(page)).toEqual([["will fail", "conv-a"]]);
  });
}, 40_000);

browserTest("assistant_a_slow_chat_never_lands_over_the_one_chosen_after_it", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.evaluate(() => { (window as any).convDelay = { "conv-b": 900 }; });
    await column(page).getByRole("button", { name: "Why reviews" }).click();
    await page.getByText("Loading this chat…").waitFor();
    await column(page).getByRole("button", { name: "What needs me today" }).click();
    await transcript(page).getByText(A).waitFor();
    await page.waitForTimeout(1200);
    expect(await transcript(page).getByText(B).count()).toBe(0);
    await page.getByRole("heading", { level: 2, name: "What needs me today" }).waitFor();
  });
}, 40_000);

browserTest("assistant_set_aside_proposals_and_drafts_stay_with_their_chat_on_both_faces", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await draft(page).fill("draft of the first chat");
    await choose(page, "Retry the failed updater");
    const prompt = page.getByRole("region", { name: "Retry task" });
    await prompt.waitFor();
    await page.waitForTimeout(700);
    await prompt.getByRole("button", { name: "Reply instead" }).click();
    await page.getByRole("button", { name: "1 proposal waiting" }).waitFor();
    expect(await draft(page).inputValue()).toBe("");
    await draft(page).fill("draft of the third chat");
    // Neither the proposal nor the draft follows to another chat.
    await choose(page, "What needs me today");
    await transcript(page).getByText(A).waitFor();
    expect(await page.getByRole("button", { name: "1 proposal waiting" }).count()).toBe(0);
    expect(await draft(page).inputValue()).toBe("draft of the first chat");
    await fullView(page);
    expect(await draft(page).inputValue()).toBe("draft of the first chat");
    await column(page).getByRole("button", { name: "Retry the failed updater" }).click();
    await page.getByRole("button", { name: "1 proposal waiting" }).waitFor();
    expect(await draft(page).inputValue()).toBe("draft of the third chat");
    await page.getByRole("button", { name: "1 proposal waiting" }).click();
    await prompt.waitFor();
    // The chats and the way back stay in reach while a proposal holds the composer's place.
    await backToSheet(page);
    await prompt.waitFor();
    await choose(page, "What needs me today");
    await prompt.waitFor({ state: "detached" });
    // A new chat starts empty and takes no chat's draft away.
    await pill(page).click();
    await menu(page).getByRole("button", { name: "New chat" }).click();
    expect(await draft(page).inputValue()).toBe("");
    await choose(page, "What needs me today");
    expect(await draft(page).inputValue()).toBe("draft of the first chat");
  });
}, 60_000);

browserTest("assistant_a_question_refused_after_switching_returns_to_its_own_chats_draft", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.evaluate(() => { (window as any).askDelay = 800; (window as any).failAfterDelay = "Refused."; });
    await ask(page, "asked in the first chat");
    await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
    await page.waitForTimeout(1000);
    expect(await draft(page).inputValue()).toBe("");
    expect(await page.getByText("Refused.").count()).toBe(0);
    await choose(page, "What needs me today");
    await page.waitForFunction(() => document.querySelector<HTMLInputElement>("#assistant-draft")?.value === "asked in the first chat");
  });
}, 40_000);

browserTest("assistant_a_question_still_on_its_way_is_followed_when_its_chat_is_opened_again", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.evaluate(() => { (window as any).askDelay = 1500; });
    await ask(page, "slow to be taken");
    await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
    await choose(page, "What needs me today");
    await transcript(page).getByText(A).waitFor();
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.waitForTimeout(400);
    expect(await streams(page)).toEqual(["turn-1"]);
    expect(await asks(page)).toEqual([["slow to be taken", "conv-a"]]);
    await finish(page, "turn-1");
    await transcript(page).getByText("Three tasks need you.").waitFor();
  });
}, 40_000);

browserTest("assistant_unmounting_while_a_question_is_on_its_way_starts_no_follower", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.evaluate(() => { (window as any).askDelay = 600; });
    await ask(page, "never followed");
    await page.evaluate(() => (window as any).unmount());
    await page.waitForFunction(() => (window as any).asked.length === 1);
    await page.waitForTimeout(400);
    expect(await streams(page)).toEqual([]);
  });
}, 30_000);

browserTest("assistant_keys_on_the_full_view_never_run_page_shortcuts", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await draft(page).focus();
    await page.keyboard.type("sgts");
    await page.keyboard.press("Meta+9");
    // Escape collapses the full view (and never reaches the page); ⇧⌘E brings it back in place.
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "Expand assistant" }).waitFor();
    await page.keyboard.press("Meta+Shift+e");
    await column(page).getByLabel("Find a chat").focus();
    await page.keyboard.type("sgt");
    await column(page).getByLabel("Find a chat").fill("");
    await column(page).getByRole("button", { name: "What needs me today" }).focus();
    await page.keyboard.type("sgts");
    await transcript(page).focus();
    await page.keyboard.type("sgts");
    expect(await page.evaluate(() => [(window as any).pageKeys, (window as any).pageEscapes])).toEqual([["Meta-9"], 0]);
    // Outside the page's own content they work as everywhere.
    await page.locator(".pc-rail__item").first().focus();
    await page.keyboard.press("s");
    expect(await page.evaluate(() => (window as any).pageKeys)).toEqual(["Meta-9", "s"]);
  });
}, 40_000);

browserTest("assistant_a_proposal_never_takes_focus_from_the_chat_list", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "please retry the failed task");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await column(page).getByLabel("Find a chat").fill("why");
    await finish(page, "turn-1");
    await page.getByRole("region", { name: "Retry task" }).waitFor();
    await page.waitForTimeout(200);
    await page.keyboard.type(" rev");
    expect(await column(page).getByLabel("Find a chat").inputValue()).toBe("why rev");
    await expect(column(page).getByRole("listitem").count()).resolves.toBe(1);
  });
}, 40_000);

browserTest("assistant_a_proposal_leaves_the_sheets_open_chat_menu_and_its_focus_alone", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "please retry the failed task");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await pill(page).click();
    await focused(page, '[data-chat="conv-a"]');
    await page.keyboard.press("ArrowDown");
    await focused(page, '[data-chat="conv-b"]');
    await menu(page).evaluate(el => { (el as any).kept = true; });
    // The list is read again when the answer ends; the row with focus also moves to the top.
    await page.evaluate(() => { const w = window as any; w.chats.find((c: any) => c.id === "conv-b").updatedAt += 500; });
    await finish(page, "turn-1");
    await page.getByRole("region", { name: "Retry task" }).waitFor();
    await page.waitForFunction(() => document.querySelector("[data-chat]")?.getAttribute("data-chat") === "conv-b");
    await page.waitForTimeout(200);
    await focused(page, '[data-chat="conv-b"]');
    expect(await menu(page).evaluate(el => (el as any).kept)).toBe(true);
    expect(await announced(page)).toContain("pacer needs your answer: Retry task");
    // Answering the proposal from here, too, keeps one menu: Escape returns to its button, and the prompt is still there.
    await page.keyboard.press("Escape");
    await menu(page).waitFor({ state: "detached" });
    await page.waitForFunction(() => document.activeElement?.getAttribute("aria-label")?.startsWith("Chats:"));
    await expect(page.getByRole("region", { name: "Retry task" }).isVisible()).resolves.toBe(true);
    // Going away again (Reply instead) does not close a menu opened over the prompt either.
    await page.waitForTimeout(700);
    await page.locator(".pc-assistant-prompt").getByRole("button", { name: "Reply instead" }).evaluate(el => (el as HTMLElement).focus());
    await page.keyboard.press("Enter");
    await focused(page, 'input[aria-label="Ask pacer"]');
  });
}, 40_000);

browserTest("assistant_full_view_keeps_the_repository_scope_there_back_and_after_a_reload", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?hold&chats");
    await page.evaluate(() => { location.hash = "#/insights?repo=acme"; });
    await openSheet(page);
    await transcript(page).getByText(A).waitFor();
    const scope = page.getByRole("combobox", { name: "Change context" }).or(page.getByRole("button", { name: "Change context" })).first();
    await scope.click();
    await page.getByRole("option", { name: /repository/i }).click();
    const shown = () => page.waitForFunction(() => /repository/i.test(document.querySelector(".pc-aurora-scope")?.textContent ?? ""));
    await shown();
    await fullView(page);
    expect(await page.evaluate(() => location.hash)).toBe("#/insights?repo=acme");
    await shown();
    // Its address keeps it too, and the browser's own Back and Forward.
    await backToSheet(page);
    await page.evaluate(() => { location.hash = "#/assistant?repo=acme"; });
    await column(page).waitFor();
    await shown();
    await page.goBack(); await page.waitForFunction(() => location.hash === "#/insights?repo=acme");
    await page.goForward(); await column(page).waitFor();
    await shown();
    await draft(page).focus();
    await ask(page, "about this repository");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await page.evaluate(() => (window as any).asked[0].scope)).toEqual({ kind: "repo", repo: "acme" });
    await finish(page, "turn-1");
    await backToSheet(page);
    expect(await page.evaluate(() => location.hash)).toBe("#/insights?repo=acme");
    await shown();
    // Reloaded on the full view's address: the same choice, and the way back stays in the repository.
    await page.evaluate(() => { location.hash = "#/assistant?repo=acme"; });
    await column(page).waitFor();
    await page.reload();
    await page.evaluate(css => { document.head.insertAdjacentHTML("beforeend", `<style>${css}</style>`); }, built.css);
    await page.evaluate(async code => { const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" })); await import(url); URL.revokeObjectURL(url); }, built.source);
    await column(page).waitFor();
    await shown();
    await backToSheet(page);
    expect(await page.evaluate(() => location.hash)).toBe("#/?repo=acme");
  } finally { await browser.close(); }
}, 60_000);

browserTest("assistant_full_view_says_when_it_cannot_load_and_tries_again", async () => {
  const built = await build({ hostFails: true });
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await page.addInitScript(() => { (window as any).hostFails = true; });
    await open(page, built, "?hold&chats");
    await page.evaluate(() => { location.hash = "#/assistant"; });
    const heading = page.getByRole("heading", { level: 1 });
    await page.getByRole("alert").getByText("Could not load the assistant.").waitFor();
    await expect(heading.allTextContents()).resolves.toEqual(["Assistant"]);
    const box = (await heading.boundingBox())!;
    expect(box.x - (await page.locator("#main-content").boundingBox())!.x).toBeGreaterThanOrEqual(16);
    expect(await page.locator(".pc-side-panel").count()).toBe(0);
    await page.getByRole("button", { name: "Try again" }).click();
    await page.getByRole("alert").getByText("Could not load the assistant.").waitFor();
    await page.evaluate(() => { (window as any).hostFails = false; });
    await page.getByRole("button", { name: "Try again" }).click();
    await transcript(page).getByText(A).waitFor();
    await expect(heading.allTextContents()).resolves.toEqual(["Assistant"]);
    await page.getByRole("heading", { level: 2, name: "What needs me today" }).waitFor();
    await focused(page, 'input[aria-label="Ask pacer"]');
    // Operations not known (yet): still a page with its name.
    await page.evaluate(() => (window as any).setOps([]));
    await page.getByRole("status").getByText("Loading the assistant…").waitFor();
    await expect(heading.allTextContents()).resolves.toEqual(["Assistant"]);
    await page.evaluate(() => (window as any).setOps(["task.get"]));
    await page.getByText("Update pacer to use the assistant.").waitFor();
    await expect(heading.allTextContents()).resolves.toEqual(["Assistant"]);
    await page.evaluate(() => (window as any).endSession());
    await page.getByRole("heading", { level: 1, name: "Session ended." }).waitFor();
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_full_view_keeps_a_long_title_readable_at_every_width", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await column(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    await draft(page).focus();
    await ask(page, "keep working");
    await page.getByText("Working", { exact: true }).waitFor();
    for (const width of [1440, 1100, 1099, 900, 800, 768, 767, 700, 600, 561, 560, 375, 320]) {
      await page.setViewportSize({ width, height: 800 });
      await page.waitForTimeout(150);
      // The full view's title, where it has one; on narrow screens the sheet's chat button carries it.
      const title = (await (width > 560 ? page.getByRole("heading", { level: 2 }).first() : pill(page)).boundingBox())!;
      expect(title.width, `${width}px`).toBeGreaterThanOrEqual(150);
      expect(title.x + title.width, `${width}px`).toBeLessThanOrEqual(width);
      expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth), `${width}px`).toBe(true);
      // The chats are a panel where there is room for both panels, and a menu elsewhere.
      await expect(column(page).count(), `${width}px`).resolves.toBe(width >= 1100 ? 1 : 0);
      await expect(pill(page).count(), `${width}px`).resolves.toBe(width >= 1100 ? 0 : 1);
    }
  });
}, 60_000);

browserTest("assistant_chat_column_is_the_frames_left_panel", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    // The chats are the full view's left panel, floating on the aurora; the page's own side panels are hidden behind it.
    await expect(page.locator(".pc-aurora__panel--start").getByRole("navigation", { name: "Chats" }).count()).resolves.toBe(1);
    expect(await page.evaluate(() => !!document.querySelector("#main-content nav[aria-label=Chats]"))).toBe(false);
    expect((await page.locator(".pc-aurora__panel--start").boundingBox())!.width).toBe(272);
    const toggle = page.getByRole("button", { name: "Toggle left panel" });
    await toggle.click();
    await column(page).waitFor({ state: "detached" });
    // Closed, the chats are a menu in the header, so they stay in reach.
    await pill(page).click();
    await menu(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    await toggle.click();
    await column(page).waitFor();
    await expect(pill(page).count()).resolves.toBe(0);
    // Another page's frame does not keep it.
    await page.evaluate(() => { location.hash = "#/insights"; });
    await column(page).waitFor({ state: "detached" });
    expect(await page.locator(".pc-side-panel--left").count()).toBe(0);
  });
}, 40_000);

browserTest("assistant_chat_column_keeps_focus_on_a_row_the_list_moves", async () => {
  await inFullView("?hold&chats", async page => {
    const touch = (id: string) => page.evaluate(at => { const w = window as any; w.chats.find((c: any) => c.id === at).updatedAt = Math.floor(Date.now() / 1000) + (w.later = (w.later ?? 0) + 10); }, id);
    const first = (id: string) => page.waitForFunction(at => document.querySelector("[data-chat]")?.getAttribute("data-chat") === at, id);
    await transcript(page).getByText(A).waitFor();
    // The list is read again when the answer ends: in a new order, and (the first time) with the row in another group.
    for (const [n, id] of ["conv-c", "conv-b", "conv-a"].entries()) {
      await draft(page).focus();
      await ask(page, `question ${n}`);
      await page.getByRole("button", { name: "Stop answer" }).waitFor();
      await column(page).locator(`[data-chat="${id}"]`).focus();
      await touch(id);
      await finish(page, `turn-${n + 1}`);
      await first(id);
      await page.waitForTimeout(200);
      await focused(page, `[data-chat="${id}"]`);
    }
    // Focus that was put down on the page is not taken back to the row.
    await page.evaluate(() => { const box = document.createElement("div"); box.id = "blank"; box.style.cssText = "position:fixed;left:50%;top:50%;width:20px;height:20px;z-index:9999"; document.body.append(box); });
    await page.locator("#blank").click();
    await touch("conv-c");
    await page.evaluate(() => (window as any).bump());
    await first("conv-c");
    await page.waitForTimeout(200);
    expect(await page.evaluate(() => document.activeElement === document.body)).toBe(true);
  });
}, 40_000);

browserTest("assistant_chat_column_hands_focus_to_the_chats_menu_when_closed_and_takes_it_back", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await column(page).locator('[data-chat="conv-b"]').focus();
    await page.keyboard.press("ControlOrMeta+b");
    await column(page).waitFor({ state: "detached" });
    await focused(page, 'button[aria-label^="Chats:"]');
    await page.keyboard.press("ControlOrMeta+b");
    await column(page).waitFor();
    await focused(page, 'nav[aria-label="Chats"] input');
    await page.keyboard.press("ControlOrMeta+b");
    await focused(page, 'button[aria-label^="Chats:"]');
    // From the composer the panel comes and goes without touching focus.
    await draft(page).focus();
    for (const state of ["attached", "detached"] as const) {
      await page.keyboard.press("ControlOrMeta+b");
      await column(page).waitFor({ state });
      await page.waitForTimeout(100);
      await focused(page, 'input[aria-label="Ask pacer"]');
    }
  });
}, 40_000);

browserTest("assistant_chat_column_goes_when_the_service_loses_the_assistant", async () => {
  await inFullView("?hold&chats", async page => {
    await column(page).waitFor();
    const before = await page.evaluate(() => [...(window as any).ops]);
    for (const [ops, says] of [[["task.get"], "Update pacer to use the assistant."], [[], "Loading the assistant…"]] as const) {
      await page.evaluate(names => (window as any).setOps(names), ops as unknown as string[]);
      await page.getByText(says).waitFor();
      expect(await page.locator(".pc-side-panel").count()).toBe(0);
      expect(await page.getByRole("button", { name: "Toggle left panel" }).isDisabled()).toBe(true);
    }
    await page.evaluate(names => (window as any).setOps(names), before);
    await column(page).getByRole("button", { name: "Why reviews" }).waitFor();
  });
}, 40_000);

browserTest("assistant_queue_sends_on_return_after_a_turn_that_stalled_here_but_finished", async () => {
  await inSheet("?hold&chats&stall", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "a very long one");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "after the long one");
    await page.getByText("The assistant is still working.").waitFor({ timeout: 10_000 });
    await finish(page, "turn-1");
    await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
    await choose(page, "What needs me today");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await asks(page)).toEqual([["a very long one", "conv-a"], ["after the long one", "conv-a"]]);
  });
  // Choosing the chat again, as the notice says, is the same; and one that was stopped stays paused.
  for (const state of ["done", "cancelled"]) await inFullView("?hold&chats&stall", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "a very long one");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "after the long one");
    await page.getByText("Choose this chat again to follow it.").waitFor({ timeout: 10_000 });
    await finish(page, "turn-1", state);
    await column(page).getByRole("button", { name: "What needs me today" }).click();
    if (state === "done") await page.waitForFunction(() => (window as any).asked.length === 2);
    await page.waitForTimeout(500);
    expect((await asks(page)).length).toBe(state === "done" ? 2 : 1);
  });
}, 90_000);

browserTest("assistant_a_queued_ask_refused_after_its_chat_was_left_says_so_on_return", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "second");
    await page.evaluate(() => { (window as any).askDelay = 900; (window as any).failAfterDelay = "No more questions today."; });
    await finish(page, "turn-1");
    await page.waitForFunction(() => (window as any).askAttempts.length === 2);
    await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
    await page.waitForTimeout(1200);
    expect(await page.getByText("No more questions today.").count()).toBe(0);
    await choose(page, "What needs me today");
    await queueCards(page).getByText("No more questions today.").waitFor();
    await page.waitForTimeout(400);
    expect(await page.evaluate(() => (window as any).askAttempts.length)).toBe(2);
  });
}, 40_000);

browserTest("assistant_a_queue_is_not_stranded_by_another_chats_ask_still_on_its_way", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await queueUp(page, "queued in the first");
    await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
    await finish(page, "turn-1");
    await ask(page, "asked in the second");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    await queueUp(page, "queued in the second");
    // The second chat's queued ask is slow and is refused; meanwhile the first, whose answer ended, is opened.
    await page.evaluate(() => { (window as any).askDelay = 1200; (window as any).failAfterDelay = "Refused."; });
    await finish(page, "turn-2");
    await page.waitForFunction(() => (window as any).askAttempts.length === 3);
    await choose(page, "What needs me today");
    await page.waitForFunction(() => (window as any).asked.length === 3, undefined, { timeout: 6000 });
    expect((await asks(page)).at(-1)).toEqual(["queued in the first", "conv-a"]);
  });
}, 40_000);

browserTest("assistant_fork_shows_the_copy_unless_the_reader_moved_on", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.getByRole("button", { name: "Fork chat" }).click();
    await page.getByRole("heading", { level: 2, name: "What needs me today (copy)" }).waitFor();
    await transcript(page).getByText(A).waitFor();
    expect(await page.evaluate(() => (window as any).calls.filter((c: any) => c.op === "assistant.fork").map((c: any) => c.params))).toEqual([{ id: "conv-a" }]);
  });
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.evaluate(() => { (window as any).forkDelay = 700; });
    await page.getByRole("button", { name: "Fork chat" }).click();
    await column(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    await column(page).getByRole("button", { name: "What needs me today (copy)" }).waitFor();
    await transcript(page).getByText(B).waitFor();
    // Refused: said in words, in the chat it was asked from.
    await page.evaluate(() => { (window as any).failFork = true; (window as any).forkDelay = 0; });
    await page.getByRole("button", { name: "Fork chat" }).click();
    await page.getByText("Unknown conversation.").waitFor();
    // Copied, but the copy cannot be read: the page does not say you are in it.
    await page.evaluate(() => { (window as any).failFork = false; (window as any).failConversation = "conv-copy"; });
    await page.getByRole("button", { name: "Fork chat" }).click();
    await page.getByText("Could not open this chat").waitFor();
    expect(await announced(page)).not.toContain("Copied");
    // A chat that does not exist yet has nothing to copy.
    await column(page).getByRole("button", { name: "New chat" }).click();
    expect(await page.getByRole("button", { name: "Fork chat" }).count()).toBe(0);
  });
}, 60_000);

browserTest("assistant_chat_column_pages_through_many_chats_and_finds_one", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await page.evaluate(() => { const w = window as any, now = Math.floor(Date.now() / 1000); w.chats.push(...Array.from({ length: 130 }, (_, i) => ({ id: `conv-m${i}`, title: `Older chat ${i}`, updatedAt: now - 86400 * 2 - i * 60, turns: 1, account: "localmodel" }))); });
    await fullView(page);
    await column(page).getByRole("button", { name: "Older chat 0", exact: false }).first().waitFor();
    await expect(column(page).getByRole("listitem").count()).resolves.toBe(100);
    // Only the chats read so far are searched, and that is said.
    await column(page).getByLabel("Find a chat").fill("older chat 129");
    await column(page).getByText("No match in the chats shown.").waitFor();
    await column(page).getByLabel("Find a chat").fill("");
    await column(page).getByRole("button", { name: "Show older chats" }).click();
    await page.waitForFunction(() => document.querySelectorAll('nav[aria-label="Chats"] li').length === 133);
    expect(await column(page).getByRole("button", { name: "Show older chats" }).count()).toBe(0);
    await column(page).getByLabel("Find a chat").fill("OLDER CHAT 129");
    await expect(column(page).getByRole("listitem").count()).resolves.toBe(1);
    await column(page).getByLabel("Find a chat").fill("nothing like it");
    await column(page).getByText("No chat matches.").waitFor();
    // The page itself never scrolls: the list scrolls inside its column, and the composer stays in view.
    await column(page).getByLabel("Find a chat").fill("");
    const box = (await draft(page).boundingBox())!;
    expect(box.y + box.height).toBeLessThan(900);
  });
}, 60_000);

browserTest("assistant_chats_and_the_full_view_fit_phone_width", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 375, height: 780 } });
    await open(page, built, "?hold&chats");
    await openSheet(page);
    await transcript(page).getByText(A).waitFor();
    const fits = async (name: string) => {
      const box = (await menu(page).boundingBox())!;
      expect(box.x, name).toBeGreaterThanOrEqual(0); expect(box.x + box.width, name).toBeLessThanOrEqual(375); expect(box.y, name).toBeGreaterThanOrEqual(0); expect(box.y + box.height, name).toBeLessThanOrEqual(780);
      for (const row of await menu(page).getByRole("button").all()) expect((await row.boundingBox())!.height, name).toBeGreaterThanOrEqual(36);
      expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth), name).toBe(true);
    };
    await pill(page).click();
    await menu(page).getByRole("listitem").first().waitFor();
    await fits("sheet");
    await page.keyboard.press("Escape");
    // Narrow screens have no Expand: the sheet already fills the window. The full view's address opens the same one column.
    expect(await page.getByRole("button", { name: "Expand assistant" }).count()).toBe(0);
    await page.evaluate(() => { location.hash = "#/assistant"; });
    await page.waitForFunction(() => location.hash === "#/assistant");
    // One column: the chats are a menu here too.
    expect(await column(page).count()).toBe(0);
    await pill(page).click();
    await menu(page).getByRole("listitem").first().waitFor();
    await fits("full view");
    await menu(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    const box = (await draft(page).boundingBox())!, nav = (await page.locator(".pc-bottom-bar").boundingBox())!;
    expect(box.y + box.height).toBeLessThanOrEqual(nav.y);
    // Close leaves the address for the page the user was on.
    await page.getByRole("button", { name: "Close assistant" }).click();
    await page.waitForFunction(() => location.hash === "#/dispatch" && document.querySelector(".pc-aurora")?.getAttribute("data-state") === "closed");
  } finally { await browser.close(); }
}, 40_000);

browserTest("assistant_chats_screenshots", async () => {
  const dir = process.env.PACER_SHOTS_DIR;
  if (!dir) return;
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const [name, viewport] of [["1440", { width: 1440, height: 900 }], ["375", { width: 375, height: 780 }], ["800", { width: 800, height: 800 }], ["600", { width: 600, height: 800 }]] as const) {
      for (const colorScheme of ["light", "dark"] as const) {
        const page = await browser.newPage({ viewport, colorScheme });
        await open(page, built, "?hold&chats");
        await openSheet(page);
        await transcript(page).getByText(A).waitFor();
        await ask(page, "Which tasks need me right now, and what should I do first?");
        await page.getByRole("button", { name: "Stop answer" }).waitFor();
        await queueUp(page, "Then compare this week with last week.");
        await page.waitForTimeout(400);
        await page.screenshot({ path: `${dir}/sheet-${name}-${colorScheme}.png` });
        await pill(page).click();
        await menu(page).getByText("answering now").waitFor();
        await page.waitForTimeout(300);
        await page.screenshot({ path: `${dir}/sheet-menu-${name}-${colorScheme}.png` });
        await page.keyboard.press("Escape");
        await page.getByRole("button", { name: "Expand assistant" }).click();
        await page.getByRole("button", { name: "Collapse assistant" }).waitFor();
        await page.waitForTimeout(400);
        await page.screenshot({ path: `${dir}/full-${name}-${colorScheme}.png` });
        if (name === "375") { await pill(page).click(); await menu(page).getByText("answering now").waitFor(); await page.screenshot({ path: `${dir}/full-menu-${name}-${colorScheme}.png` }); await page.keyboard.press("Escape"); }
        await finish(page, "turn-1", "cancelled");
        if (name === "1440") { await column(page).getByRole("button", { name: "Retry the failed updater" }).click(); await page.getByRole("region", { name: "Retry task" }).waitFor(); await page.waitForTimeout(300); await page.screenshot({ path: `${dir}/full-prompt-${name}-${colorScheme}.png` }); }
        await page.close();
      }
    }
  } finally { await browser.close(); }
}, 120_000);

// Where this chat runs (`?places`: the service says which account and backend a chat runs on).
const PLACES = "?hold&chats&places";
const agentPill = (page: Page) => page.getByRole("button", { name: /^Where this chat runs/ });
const panel = (page: Page) => page.getByRole("dialog", { name: "Where this chat runs" });
const placeAt = (page: Page, key: string) => panel(page).locator(`[data-place="${key}"]`);
const settingsCalls = (page: Page) => page.evaluate(() => (window as any).settingsCalls);
const START = { name: /^New chat here/ };
async function inPlaces(body: (page: Page) => Promise<void>, search = PLACES) {
  await inSheet(search, async page => { await transcript(page).getByText(A).waitFor(); await body(page); });
}

browserTest("runs_on_rows_say_what_each_agent_declares_and_a_passed_check_turns_into_a_new_chat", async () => {
  await inPlaces(async page => {
    await agentPill(page).click();
    const oc = placeAt(page, "executor:oc"), claude = placeAt(page, "executor:claude-digest");
    await oc.waitFor();
    expect(await oc.getByText("This chat").count()).toBe(1);
    expect(await oc.getByText("Live tools · resumes after a restart").count()).toBe(1);
    expect(await oc.getByRole("button").count()).toBe(0);
    const local = placeAt(page, "pacer:localmodel");
    expect(await local.getByText("Ready").count()).toBe(1);
    expect(await local.getByText("Live tools", { exact: true }).count()).toBe(1);
    const codex = placeAt(page, "executor:codex");
    expect(await codex.locator(".pc-pill").textContent()).toMatch(/^Out of quota · back \S+ \d\d:\d\d$/);
    expect(await codex.getByRole("button").count()).toBe(0);
    expect(await codex.getByText("Answers from a summary only · resumes after a restart").count()).toBe(1);
    expect(await placeAt(page, "pacer:broken").getByText("Not ready").count()).toBe(1);
    // No model list of its own: no select.
    expect(await panel(page).getByLabel("Model", { exact: true }).count()).toBe(0);
    expect(await claude.getByText("Check needed").count()).toBe(1);
    expect(await claude.getByText("The CLI version changed.").count()).toBe(1);
    expect(await claude.getByRole("button", START).count()).toBe(0);
    await claude.getByRole("button", { name: /^Run check/ }).click();
    await claude.getByRole("button", START).waitFor();
    expect(await page.evaluate(() => (window as any).selftestCalls)).toEqual([{ account: "claude-digest" }]);
    expect(await claude.getByText("Ready").count()).toBe(1);
    expect(await settingsCalls(page)).toEqual([]);
    // Escape closes the panel only, and the sheet keeps its place.
    await page.keyboard.press("Escape");
    await panel(page).waitFor({ state: "detached" });
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open");
    await focused(page, '[aria-label^="Where this chat runs"]');
  }, `${PLACES}&passes`);
}, 30_000);

browserTest("runs_on_switching_takes_a_summary_along_and_leaves_the_old_chat_alone", async () => {
  await inPlaces(async page => {
    await agentPill(page).click();
    await placeAt(page, "pacer:localmodel").getByRole("button", START).click();
    // Nothing is saved before the choice is confirmed.
    const withSummary = page.getByRole("button", { name: "Start with a summary" });
    await withSummary.waitFor();
    expect(await settingsCalls(page)).toEqual([]);
    // The turn that just ended still holds the slot: asked once more.
    await page.evaluate(() => { (window as any).summaryResults = [{ summarised: false, reason: "The assistant is still answering. Wait for it, or cancel the answer." }]; });
    await withSummary.click();
    await panel(page).waitFor({ state: "detached", timeout: 8000 });
    expect(await page.evaluate(() => (window as any).summaries)).toEqual([{ id: "conv-a" }, { id: "conv-a" }]);
    expect(await settingsCalls(page)).toEqual([{ account: "localmodel", backend: "pacer", runner: null, expect_rev: 4 }]);
    await page.getByText("Your first question takes the summary of “What needs me today” along.").waitFor();
    await focused(page, 'input[aria-label="Ask pacer"]');
    await ask(page, "And now?");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await page.evaluate(() => (window as any).asked[0])).toMatchObject({ text: "And now?", seedFrom: "conv-a" });
    expect(await page.evaluate(() => (window as any).asked[0].conversationId)).toBeUndefined();
    // The seed belongs to that chat alone.
    await finish(page, "turn-1");
    await choose(page, "What needs me today");
    await transcript(page).getByText(A).waitFor();
    // The old chat is where it was, and says so; nothing can be asked in it now.
    await page.getByText("This chat runs on another agent").waitFor();
    await draft(page).fill("hello?");
    expect(await page.getByRole("button", { name: "Send", exact: true }).isDisabled()).toBe(true);
    await page.keyboard.press("Enter");
    expect(await askedTexts(page)).toEqual(["And now?"]);
    expect(await draft(page).inputValue()).toBe("hello?");
    // From here a new chat starts with the summary it already has.
    await page.getByRole("button", { name: "New chat here", exact: true }).click();
    await page.getByText("Your first question takes the summary").waitFor();
    await page.getByRole("button", { name: /^Chats:/ }).click();
    await menu(page).getByRole("button", { name: "New chat" }).click();
    expect(await page.getByText("Your first question takes the summary").count()).toBe(0);
  });
}, 40_000);

browserTest("runs_on_a_summary_can_be_skipped_or_fail_without_changing_anything", async () => {
  await inPlaces(async page => {
    await page.evaluate(() => { (window as any).summaryResults = [{ summarised: false, reason: "oc has no capacity left." }]; });
    await agentPill(page).click();
    const start = placeAt(page, "pacer:localmodel").getByRole("button", START);
    await start.click();
    await page.getByRole("button", { name: "Start with a summary" }).click();
    await page.getByText("No summary: oc has no capacity left. Nothing has changed yet.").waitFor();
    await page.getByRole("button", { name: "Cancel", exact: true }).click();
    expect(await settingsCalls(page)).toEqual([]);
    expect(await start.isEnabled()).toBe(true);
    await page.waitForFunction(() => document.activeElement?.getAttribute("aria-label")?.startsWith("New chat here: pacer") === true);
    // By keyboard, before anything was asked for: the same.
    await page.keyboard.press("Enter");
    await page.getByRole("button", { name: "Start with a summary" }).waitFor();
    await focused(page, ".pc-runs-on__step");
    await page.keyboard.press("Tab"); await page.keyboard.press("Tab"); await page.keyboard.press("Tab"); await page.keyboard.press("Enter");
    await page.getByRole("button", { name: "Start with a summary" }).waitFor({ state: "detached" });
    await page.waitForFunction(() => document.activeElement?.getAttribute("aria-label")?.startsWith("New chat here: pacer") === true);
    // Skipped while it is being written: the chat says it starts without it, and no seed is sent.
    await page.evaluate(() => { (window as any).summaryDelay = 120_000; });
    await start.click();
    await page.getByRole("button", { name: "Start with a summary" }).click();
    await page.getByText("Summarising this chat.").waitFor();
    await page.getByRole("button", { name: "Start without it" }).click();
    await page.getByText("This chat starts empty, without a summary of “What needs me today”.").waitFor();
    expect(await settingsCalls(page)).toHaveLength(1);
    // The service stopped writing it, so the next question is not refused.
    expect(await page.evaluate(() => (window as any).cancelled)).toEqual(["conv-a"]);
    await focused(page, 'input[aria-label="Ask pacer"]');
    await ask(page, "Fresh");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await page.evaluate(() => "seedFrom" in (window as any).asked[0])).toBe(false);
  });
}, 40_000);

browserTest("runs_on_a_summary_step_never_takes_focus_from_a_reader_already_on_its_buttons", async () => {
  await inPlaces(async page => {
    const onCancel = () => page.evaluate(() => (document.activeElement as HTMLElement | null)?.textContent === "Cancel");
    await agentPill(page).click();
    const start = placeAt(page, "pacer:localmodel").getByRole("button", START);
    await start.focus();
    // Three Tabs, to Cancel, right after the commit that draws the step and before any deferred effect.
    await page.evaluate(() => {
      const seen = new MutationObserver(() => {
        if (!document.querySelector(".pc-runs-on__step")) return;
        seen.disconnect();
        for (let n = 0; n < 3; n++) document.querySelector("dialog[open]")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }));
        (window as any).tabbedTo = document.activeElement?.textContent;
      });
      seen.observe(document.body, { childList: true, subtree: true });
    });
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).tabbedTo !== undefined);
    expect(await page.evaluate(() => (window as any).tabbedTo)).toBe("Cancel");
    await page.waitForTimeout(250);
    expect(await onCancel()).toBe(true);
    await page.keyboard.press("Enter");
    await page.locator(".pc-runs-on__step").waitFor({ state: "detached" });
    expect(await settingsCalls(page)).toEqual([]);
    expect(await page.evaluate(() => (window as any).summaries)).toEqual([]);
    // Nor when a summary fails while the reader is on Cancel.
    await page.evaluate(() => { const w = window as any; w.summaryDelay = 700; w.summaryResults = [{ summarised: false, reason: "oc has no capacity left." }]; });
    await start.click();
    await page.getByRole("button", { name: "Start with a summary" }).click();
    await page.getByText("Summarising this chat.").waitFor();
    await focused(page, ".pc-runs-on__step");
    await page.getByRole("button", { name: "Cancel", exact: true }).focus();
    await page.getByText("No summary: oc has no capacity left.").waitFor();
    await page.waitForTimeout(250);
    expect(await onCancel()).toBe(true);
  });
}, 30_000);

browserTest("runs_on_closing_the_panel_drops_the_summary_and_a_refused_save_keeps_the_chat", async () => {
  await inPlaces(async page => {
    await page.evaluate(() => { (window as any).summaryDelay = 120_000; });
    await agentPill(page).click();
    await placeAt(page, "pacer:localmodel").getByRole("button", START).click();
    await page.getByRole("button", { name: "Start with a summary" }).click();
    await panel(page).getByRole("button", { name: "Close" }).click();
    await page.waitForFunction(() => (window as any).cancelled.length === 1 && !(window as any).slot);
    expect(await settingsCalls(page)).toEqual([]);
    // Cancel ends it too: the next one is not refused.
    await agentPill(page).click();
    await placeAt(page, "pacer:localmodel").getByRole("button", START).click();
    await page.getByRole("button", { name: "Start with a summary" }).click();
    await page.getByRole("button", { name: "Cancel", exact: true }).click();
    await page.waitForFunction(() => (window as any).cancelled.length === 2 && !(window as any).slot);
    expect(await settingsCalls(page)).toEqual([]);
    await panel(page).getByRole("button", { name: "Close" }).click();
    await page.evaluate(() => { (window as any).failSettings = "Choose an endpoint account with a model."; (window as any).summaryDelay = 0; });
    await agentPill(page).click();
    await placeAt(page, "pacer:localmodel").getByRole("button", START).click();
    await page.getByRole("button", { name: "Start empty" }).click();
    await panel(page).getByRole("alert").getByText("Choose an endpoint account with a model.").waitFor();
    await page.keyboard.press("Escape");
    expect(await transcript(page).getByText(A).count()).toBe(1);
    await page.getByText("This chat runs on another agent").waitFor({ state: "detached" });
  });
}, 30_000);

browserTest("runs_on_a_chat_that_moved_can_be_continued_by_choosing_its_agent_again", async () => {
  await inPlaces(async page => {
    await page.evaluate(() => { const w = window as any; w.checked = true; w.assistantStatus = { ...w.assistantStatus, account: "localmodel", backend: "pacer", cli: undefined }; w.assistantSettings = { ...w.assistantSettings, account: "localmodel", backend: "pacer" }; });
    await page.keyboard.press("Meta+j"); await page.keyboard.press("Meta+j");
    await page.getByText("This chat runs on another agent").waitFor();
    await agentPill(page).click();
    await placeAt(page, "executor:oc").getByRole("button", { name: /^Continue here/ }).click();
    await page.getByRole("dialog", { name: "Answer through OpenCode?" }).getByRole("button", { name: "Use OpenCode" }).click();
    await placeAt(page, "executor:oc").getByText("This chat").waitFor();
    expect(await settingsCalls(page)).toEqual([{ account: "oc", backend: "executor", runner: null, expect_rev: 4 }]);
    await page.keyboard.press("Escape");
    await page.getByText("This chat runs on another agent").waitFor({ state: "detached" });
    expect(await transcript(page).getByText(A).count()).toBe(1);
  });
}, 30_000);

browserTest("runs_on_a_chat_from_before_its_backend_was_recorded_is_where_it_was_answered", async () => {
  // Its account is the one in use: the same step as any other switch, and nothing saved before it.
  await inPlaces(async page => {
    await agentPill(page).click();
    await placeAt(page, "executor:oc").getByText("This chat").waitFor();
    expect(await panel(page).getByText("This chat", { exact: true }).count()).toBe(1);
    await placeAt(page, "pacer:localmodel").getByRole("button", START).click();
    await page.getByRole("button", { name: "Start with a summary" }).waitFor();
    expect(await settingsCalls(page)).toEqual([]);
    await page.getByRole("button", { name: "Start with a summary" }).click();
    await page.getByText("Your first question takes the summary of “What needs me today” along.").waitFor();
    expect(await page.evaluate(() => (window as any).summaries)).toEqual([{ id: "conv-a" }]);
  }, `${PLACES}&unrecorded&both`);
  // The assistant moved to another account: only the chat's own rows continue it.
  const elsewhere = (page: Page) => page.evaluate(() => { const w = window as any, to = { account: "localmodel", backend: "pacer" }; w.assistantStatus = { ...w.assistantStatus, ...to, cli: undefined }; w.assistantSettings = { ...w.assistantSettings, ...to }; });
  await inPlaces(async page => {
    await elsewhere(page);
    await page.keyboard.press("Meta+j"); await page.keyboard.press("Meta+j");
    await page.getByText("It started on oc, and the assistant now answers on localmodel.").waitFor();
    await agentPill(page).click();
    await placeAt(page, "executor:oc").getByText("This chat").waitFor();
    expect(await placeAt(page, "pacer:localmodel").getByText("This chat").count()).toBe(0);
    await placeAt(page, "executor:oc").getByRole("button", { name: /^Continue here/ }).click();
    await page.getByRole("dialog", { name: "Answer through OpenCode?" }).getByRole("button", { name: "Use OpenCode" }).click();
    await page.waitForFunction(() => (window as any).settingsCalls.length === 1);
    // The button that did it is gone; focus stays in the panel.
    await page.waitForFunction(() => !!document.activeElement?.closest("dialog"));
    await page.keyboard.press("Escape");
    await page.getByText("This chat runs on another agent").waitFor({ state: "detached" });
  }, `${PLACES}&unrecorded`);
  // Its account answers both ways and which one is unknown: neither is called this chat's, both can continue it.
  await inPlaces(async page => {
    await elsewhere(page);
    await page.keyboard.press("Meta+j"); await page.keyboard.press("Meta+j");
    await agentPill(page).click();
    await placeAt(page, "executor:oc").getByRole("button", { name: /^Continue here/ }).waitFor();
    expect(await placeAt(page, "pacer:oc").getByRole("button", { name: /^Continue here/ }).count()).toBe(1);
    expect(await panel(page).getByText("This chat", { exact: true }).count()).toBe(0);
  }, `${PLACES}&unrecorded&both`);
}, 60_000);

browserTest("runs_on_the_chat_row_the_pill_and_the_panel_show_the_same_agent", async () => {
  await inFullView(`${PLACES}&both`, async page => {
    await transcript(page).getByText(A).waitFor();
    /** The chat's mark in its three places: the vendor (or the account's initials) each one draws. */
    const same = (id: string, mark: string) => page.waitForFunction(([id, mark]) => [`[data-chat="${id}"]`, ".pc-assistant-pill--agent", ".pc-runs-on-column"].every(at => {
      const el = document.querySelector(`${at} .pc-agent-mark`);
      return el && (el.classList.contains("pc-agent-mark--unknown") ? el.textContent : [...el.classList].map(c => /^pc-agent-mark--(?!hairline)(.*)/.exec(c)?.[1]).find(Boolean)) === mark;
    }), [id, mark], { timeout: 4000 });
    // The assistant is on OpenCode here, and so is the chat.
    await same("conv-a", "opencode");
    // Answered by pacer's agent on the same account: not OpenCode, wherever the assistant is now.
    await page.evaluate(() => { const w = window as any; w.chats[0].backend = "pacer"; w.bump(); });
    await same("conv-a", "OC");
    // On another agent than the assistant's: still its own.
    await column(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    await same("conv-b", "claude-code");
    expect(await agentPill(page).textContent()).toContain("Claude Code");
    // An endpoint of which pacer knows no vendor, and no account at all.
    for (const [account, mark] of [["localmodel", "LO"], ["removed", "RE"]] as const) {
      await page.evaluate(account => { const w = window as any; Object.assign(w.chats[1], { account, backend: "pacer" }); w.bump(); }, account);
      await same("conv-b", mark);
    }
    // The assistant is set to an agent CLI's account that is gone: the status names no CLI, and none is guessed.
    await page.evaluate(() => { const w = window as any; w.chats[1].backend = "executor"; w.assistantStatus = { configured: true, available: false, account: "removed", backend: "executor", reason: "Unknown account.", limits: {}, today: { turns: 0, input: 0, output: 0 } }; w.bump(); document.dispatchEvent(new Event("visibilitychange")); });
    await page.locator("[data-assistant-refusal]").waitFor();
    await same("conv-b", "RE");
    expect(await agentPill(page).textContent()).toContain("removed");
  });
}, 40_000);

browserTest("runs_on_says_whether_a_summary_really_comes_along", async () => {
  const moved = async (page: Page) => {
    await page.evaluate(() => { const w = window as any; w.assistantStatus = { ...w.assistantStatus, account: "localmodel", backend: "pacer", cli: undefined }; });
    await page.keyboard.press("Meta+j"); await page.keyboard.press("Meta+j");
    await page.getByRole("button", { name: "New chat here", exact: true }).click();
  };
  const first = async (page: Page) => { await focused(page, 'input[aria-label="Ask pacer"]'); await ask(page, "And now?"); await page.waitForFunction(() => (window as any).asked.length === 1); return page.evaluate(() => (window as any).asked[0].seedFrom ?? null); };
  await inPlaces(async page => {
    await moved(page);
    await page.getByText("“What needs me today” has no summary, so this chat starts empty.").waitFor();
    expect(await first(page)).toBeNull();
  });
  await inPlaces(async page => {
    await page.evaluate(() => { (window as any).summarised["conv-a"] = true; });
    await moved(page);
    await page.getByText("Your first question takes the summary of “What needs me today” along.").waitFor();
    expect(await first(page)).toBe("conv-a");
  });
  await inPlaces(async page => {
    await moved(page);
    await page.getByText("Your first question takes the summary of “What needs me today” along, if it has one.").waitFor();
    expect(await first(page)).toBe("conv-a");
  }, `${PLACES}&oldservice`);
}, 60_000);

browserTest("runs_on_settings_changed_elsewhere_are_shown_and_not_overwritten", async () => {
  await inPlaces(async page => {
    await agentPill(page).click();
    await placeAt(page, "pacer:localmodel").getByRole("button", START).click();
    await page.getByRole("button", { name: "Start empty" }).waitFor();
    await page.evaluate(() => { const w = window as any; w.assistantSettings = { ...w.assistantSettings, account: "claude-digest", rev: 9 }; });
    await page.getByRole("button", { name: "Start empty" }).click();
    await panel(page).getByRole("alert").getByText("The assistant’s settings were changed elsewhere.").waitFor();
    expect(await page.evaluate(() => (window as any).assistantSettings)).toMatchObject({ account: "claude-digest", rev: 9 });
    expect(await transcript(page).getByText(A).count()).toBe(1);
    await page.waitForFunction(() => document.activeElement?.getAttribute("aria-label")?.startsWith("New chat here: pacer") === true);
    // What it read again is what the next choice is made from.
    await placeAt(page, "pacer:localmodel").getByRole("button", START).click();
    await page.waitForFunction(() => (window as any).assistantSettings.account === "localmodel");
  });
}, 30_000);

browserTest("settings_assistant_a_save_never_overwrites_a_change_made_elsewhere", async () => {
  const built = await buildSettings();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await openSettings(page, built, "?already-executor");
    const elsewhere = () => page.evaluate(() => { const w = window as any; w.assistantSettings = { ...w.assistantSettings, account: "localmodel", backend: "pacer", model: "qwen", rev: 9 }; });
    await page.locator('[data-place="executor:oc"]').getByText("In use").waitFor();
    await elsewhere();
    await page.getByLabel("Questions per day").fill("7");
    const save = page.getByRole("button", { name: "Save", exact: true });
    await save.click();
    await page.getByRole("alert").getByText("The assistant’s settings were changed elsewhere.").waitFor();
    expect(await page.evaluate(() => (window as any).assistantSettings)).toMatchObject({ account: "localmodel", model: "qwen", rev: 9, limits: { turnsPerDay: 50 } });
    // They are shown as they are now, and what was typed is still there.
    await page.locator('[data-place="pacer:localmodel"]').getByText("In use").waitFor();
    expect(await page.getByLabel("Questions per day").inputValue()).toBe("7");
    await save.click();
    await page.getByText("Saved.").waitFor();
    expect(await page.evaluate(() => (window as any).assistantSettings)).toMatchObject({ account: "localmodel", backend: "pacer", model: "qwen", limits: { turnsPerDay: 7 }, retention: { days: 30 } });
    expect(await page.evaluate(() => (window as any).settingsCalls.at(-1))).toEqual({ limits: { turnsPerDay: 7 }, expect_rev: 9 });
    // The list of places follows this page's own saves, so its next change is not a conflict with them.
    await page.getByLabel("Model", { exact: true }).click();
    await page.getByRole("option", { name: "Default" }).click();
    await page.waitForFunction(() => (window as any).assistantSettings.model === null);
    // A runner with a model the account does not list can be chosen, and taken back.
    await page.getByLabel("Agent setup").click();
    await page.getByRole("option", { name: /opencode#big/ }).click();
    await page.waitForFunction(() => (window as any).assistantSettings.runner === "opencode#big");
    expect(await page.evaluate(() => (window as any).assistantSettings.account)).toBe("localmodel");
  } finally { await browser.close(); }
}, 30_000);

browserTest("runs_on_the_model_select_saves_the_choice_for_the_next_message", async () => {
  await inPlaces(async page => {
    await page.evaluate(() => { (window as any).checked = true; });
    await agentPill(page).click();
    await placeAt(page, "executor:claude-digest").getByRole("button", START).click();
    await page.getByRole("button", { name: "Start empty" }).click();
    await page.getByText("This chat starts empty").waitFor();
    await agentPill(page).click();
    const select = panel(page).getByLabel("Model", { exact: true });
    await select.click();
    await page.getByRole("option", { name: "Haiku 5.5" }).click();
    await page.waitForFunction(() => (window as any).settingsCalls.at(-1).model === "haiku");
    expect((await settingsCalls(page)).at(-1)).toEqual({ model: "haiku", expect_rev: 5 });
    expect(await panel(page).getByText("The list comes from the installed CLI, not from pacer. Changes apply from the next message.").count()).toBe(1);
    await page.waitForFunction(() => [...document.querySelectorAll("dialog button")].some(b => b.textContent?.includes("Haiku 5.5")));
    await page.evaluate(() => { (window as any).failSettings = "claude-digest does not offer that model."; });
    await select.click();
    await page.getByRole("option", { name: "Default" }).click();
    await panel(page).getByRole("alert").getByText("claude-digest does not offer that model.").waitFor();
  }, `${PLACES}&passes`);
}, 30_000);

browserTest("runs_on_the_full_view_shows_it_in_the_right_panel_and_changes_it_from_there", async () => {
  await inFullView(PLACES, async page => {
    const aside = page.getByRole("complementary", { name: "This chat" });
    await aside.getByText("OpenCode").waitFor();
    expect(await aside.getByText("Live tools").count()).toBe(1);
    expect(await aside.getByText("Titles and states of tasks.").count()).toBe(1);
    await aside.getByRole("button", { name: "Change" }).click();
    await placeAt(page, "pacer:localmodel").waitFor();
    await page.keyboard.press("Escape");
    await panel(page).waitFor({ state: "detached" });
    expect(await page.evaluate(() => location.hash)).toBe("#/assistant");
  });
  // Before anything is chosen the panel says so.
  const built = await build(), browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "?unconfigured");
    await page.evaluate(() => { location.hash = "#/assistant"; });
    await page.getByRole("complementary", { name: "This chat" }).getByText("Nothing is chosen yet.").waitFor();
  } finally { await browser.close(); }
}, 30_000);

// The composer's menus and the context meter (`?menus`: what "@" finds).
const MENUS = "?hold&chats&menus";
const commandList = (page: Page) => page.getByRole("listbox", { name: "Commands" });
const mentionList = (page: Page) => page.getByRole("listbox", { name: "Mentions" });
const highlighted = async (page: Page) => page.evaluate(() => { const id = document.activeElement?.getAttribute("aria-activedescendant"); return id ? document.getElementById(id)?.textContent ?? null : null; });
const pills = (page: Page) => page.getByRole("list", { name: "Mentions in this question" });
const pillNames = (page: Page) => pills(page).getByRole("listitem").allTextContents();
const summaries = (page: Page) => page.evaluate(() => (window as any).summaries);
const summaryNote = (page: Page) => page.locator(".pc-assistant-summary");
const sentMentions = (page: Page) => page.evaluate(() => (window as any).asked.map((a: any) => a.mentions));
async function inMenus(body: (page: Page) => Promise<void>, search = MENUS) {
  await inSheet(search, async page => { await transcript(page).getByText(A).waitFor(); await body(page); });
}
/** Types "@query" and chooses the row of that name. */
async function mention(page: Page, query: string, name: string) {
  await page.keyboard.type(`@${query}`);
  await mentionList(page).getByRole("option", { name }).click();
  await mentionList(page).waitFor({ state: "detached" });
}

browserTest("menus_slash_highlights_the_matching_command_and_enter_runs_it", async () => {
  await inMenus(async page => {
    await page.keyboard.type("/");
    await commandList(page).waitFor();
    expect((await commandList(page).getByRole("option").allTextContents()).map(t => t.split(/(?=[A-Z])/)[0])).toEqual(["/new", "/summarise", "/scope", "/fork", "/resume"]);
    await focused(page, '#assistant-draft[role="combobox"][aria-expanded="true"]');
    // Arrow keys move and wrap; focus never leaves the field.
    await page.keyboard.press("ArrowDown"); expect(await highlighted(page)).toContain("/summarise");
    await page.keyboard.press("ArrowUp"); await page.keyboard.press("ArrowUp"); expect(await highlighted(page)).toContain("/resume");
    await page.keyboard.type("su");
    expect(await commandList(page).getByRole("option").count()).toBe(1);
    expect(await highlighted(page)).toContain("/summarise");
    await page.evaluate(() => { (window as any).summaryDelay = 400; });
    await page.keyboard.press("Enter");
    await summaryNote(page).getByText("Summarising this chat.").waitFor();
    expect(await draft(page).inputValue()).toBe("");
    await summaryNote(page).getByText("Older messages are summarised.").waitFor();
    expect(await announced(page)).toContain("Older messages are summarised.");
    expect(await summaries(page)).toEqual([{ id: "conv-a" }]);
    expect(await askedTexts(page)).toEqual([]);
  });
}, 30_000);

browserTest("menus_escape_closes_only_the_menu_and_keeps_the_text_and_enter_then_sends_it", async () => {
  await inMenus(async page => {
    await page.keyboard.type("/su");
    await commandList(page).waitFor();
    await page.keyboard.press("Escape");
    await commandList(page).waitFor({ state: "detached" });
    expect(await draft(page).inputValue()).toBe("/su");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open");
    expect(await page.evaluate(() => document.querySelector("#assistant-draft")!.getAttribute("aria-expanded"))).toBe("false");
    // It stays closed while the same word is typed on.
    await page.keyboard.type("m");
    await page.waitForTimeout(100);
    expect(await commandList(page).count()).toBe(0);
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await askedTexts(page)).toEqual(["/sum"]);
    expect(await summaries(page)).toEqual([]);
    await finish(page, "turn-1");
    await page.getByRole("button", { name: "Stop answer" }).waitFor({ state: "detached" });
    await page.keyboard.type("@upd");
    await mentionList(page).getByRole("option").first().waitFor();
    await page.keyboard.press("Escape");
    await mentionList(page).waitFor({ state: "detached" });
    expect(await draft(page).inputValue()).toBe("@upd");
    await page.keyboard.press("Escape");
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("closed");
  });
}, 30_000);

browserTest("menus_a_path_or_unknown_command_is_sent_as_ordinary_text", async () => {
  await inMenus(async page => {
    let n = 0;
    for (const text of ["/usr/bin is full", "/usr", "/summarise the week"]) {
      await page.keyboard.type(text);
      expect(await commandList(page).count()).toBe(0);
      await page.keyboard.press("Enter");
      n++;
      await page.waitForFunction(count => (window as any).asked.length === count, n);
      await finish(page, `turn-${n}`);
      await page.getByRole("button", { name: "Stop answer" }).waitFor({ state: "detached" });
    }
    expect(await askedTexts(page)).toEqual(["/usr/bin is full", "/usr", "/summarise the week"]);
    expect(await summaries(page)).toEqual([]);
  });
}, 30_000);

browserTest("menus_a_command_that_cannot_run_says_why_and_enter_does_nothing", async () => {
  await inMenus(async page => {
    await ask(page, "What needs me today?");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.keyboard.type("/su");
    const row = commandList(page).getByRole("option", { name: "Wait for the answer to finish." });
    await row.waitFor();
    expect(await row.getAttribute("aria-disabled")).toBe("true");
    await page.keyboard.press("Enter"); await row.click({ force: true });
    expect(await summaries(page)).toEqual([]);
    expect(await askedTexts(page)).toEqual(["What needs me today?"]);
    expect(await queueCards(page).count()).toBe(0);
    expect(await draft(page).inputValue()).toBe("/su");
    await finish(page, "turn-1");
    await page.keyboard.press("Enter");
    await summaryNote(page).getByText("Older messages are summarised.").waitFor();
    // In a new chat there is nothing to summarise or copy.
    await page.keyboard.type("/new"); await page.keyboard.press("Enter");
    await page.keyboard.type("/");
    await commandList(page).getByText("There is nothing to summarise yet.").waitFor();
    await commandList(page).getByText("There is nothing to copy yet.").waitFor();
    await commandList(page).getByText("This is already a new chat.").waitFor();
  });
}, 30_000);

browserTest("menus_new_fork_resume_and_scope_do_what_they_say", async () => {
  await inMenus(async page => {
    await page.keyboard.type("/fork"); await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).calls.some((c: any) => c.op === "assistant.conversation" && c.params.id === "conv-copy"));
    await page.getByRole("button", { name: "Chats: What needs me today (copy)" }).waitFor();
    await page.keyboard.type("/resume"); await page.keyboard.press("Enter");
    await focused(page, ".pc-assistant-chats__panel, .pc-assistant-chats__panel *");
    await page.keyboard.press("Escape");
    await menu(page).waitFor({ state: "detached" });
    expect(await draft(page).inputValue()).toBe("");
    await draft(page).focus();
    await page.keyboard.type("/scope"); await page.keyboard.press("Tab");
    await focused(page, '[aria-label="Change context"], .pc-aurora-scope *');
    await draft(page).focus();
    await page.keyboard.type("/new"); await page.keyboard.press("Enter");
    await page.getByRole("button", { name: "Chats: New chat" }).waitFor();
    await focused(page, "#assistant-draft");
    // In the full view the chats are beside the conversation.
    await fullView(page);
    await draft(page).focus();
    await page.keyboard.type("/resume"); await page.keyboard.press("Enter");
    await focused(page, 'input[type="search"]');
  });
}, 30_000);

browserTest("menus_choosing_a_task_adds_a_pill_and_the_ask_carries_it", async () => {
  await inMenus(async page => {
    await page.keyboard.type("Why did @upd");
    const first = mentionList(page).getByRole("option", { name: "Fix updater banner" });
    await first.waitFor();
    expect(await page.evaluate(() => (window as any).taskCalls.map((c: any) => c.q))).toEqual(["upd"]);
    expect(await highlighted(page)).toContain("Fix updater banner");
    await page.keyboard.press("Enter");
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    // What was typed stays, with a space to type on after it.
    expect(await draft(page).inputValue()).toBe("Why did @upd ");
    await focused(page, "#assistant-draft");
    await page.keyboard.type("fail on @curs");
    await mentionList(page).getByRole("option", { name: "Cursor" }).waitFor();
    await page.keyboard.press("Tab");
    await page.keyboard.type("in @acme/w");
    await mentionList(page).getByRole("option", { name: "acme/web" }).click();
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await sentMentions(page)).toEqual([[{ kind: "task", id: "t-1" }, { kind: "executor", id: "cursor" }, { kind: "repo", repo: "github.com/acme/web" }]]);
    expect(await askedTexts(page)).toEqual(["Why did @upd fail on @curs in @acme/w"]);
    expect(await pills(page).count()).toBe(0);
    // The next question carries none.
    await finish(page, "turn-1");
    await page.getByRole("button", { name: "Stop answer" }).waitFor({ state: "detached" });
    await ask(page, "And now?");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await page.evaluate(() => "mentions" in (window as any).asked[1])).toBe(false);
  });
}, 30_000);

browserTest("menus_an_agents_mention_is_its_account_name", async () => {
  await inMenus(async page => {
    await mention(page, "team", "Codex · team");
    await ask(page, "how is it doing?");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await sentMentions(page)).toEqual([[{ kind: "executor", id: "team" }]]);
  });
}, 30_000);

browserTest("menus_backspace_or_the_button_removes_a_mention", async () => {
  await inMenus(async page => {
    await mention(page, "banner", "Fix updater banner");
    await mention(page, "cli", "Update the CLI check");
    await mention(page, "curs", "Cursor");
    // Removing a pill leaves the text alone.
    await page.keyboard.press("Home"); await page.keyboard.press("Backspace");
    expect(await pillNames(page)).toEqual(["Fix updater banner", "Update the CLI check"]);
    expect(await draft(page).inputValue()).toBe("@banner @cli @curs ");
    // With text before the caret Backspace is the text's.
    await page.keyboard.type("x"); await page.keyboard.press("Backspace");
    expect(await pillNames(page)).toHaveLength(2);
    // On the pill's own button too.
    await pills(page).getByRole("button", { name: "Remove Update the CLI check" }).focus();
    await page.keyboard.press("Backspace");
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    await focused(page, "#assistant-draft");
    await pills(page).getByRole("button", { name: "Remove Fix updater banner" }).click();
    expect(await pills(page).count()).toBe(0);
    expect(await draft(page).inputValue()).toBe("@banner @cli @curs ");
    await focused(page, "#assistant-draft");
    await draft(page).fill("");
    await ask(page, "plain");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await page.evaluate(() => "mentions" in (window as any).asked[0])).toBe(false);
  });
}, 30_000);

browserTest("menus_a_sixth_mention_is_refused_in_words_and_results_are_at_most_eight", async () => {
  await inMenus(async page => {
    await page.keyboard.type("@");
    await mentionList(page).getByRole("group", { name: "Tasks" }).waitFor();
    expect(await mentionList(page).getByRole("option").count()).toBe(8);
    await page.keyboard.press("Backspace");
    for (let n = 0; n < 5; n++) await mention(page, `chore`, `Chore ${n}`);
    expect(await pillNames(page)).toHaveLength(5);
    await page.keyboard.type("@chore");
    await page.locator(".pc-suggest").getByText("A question can mention five things at most. Remove one to add another.").waitFor();
    expect(await mentionList(page).count()).toBe(0);
  });
}, 30_000);

browserTest("menus_mentions_ignore_late_answers_and_show_loading_empty_and_failed_searches", async () => {
  await inMenus(async page => {
    await page.evaluate(() => { (window as any).taskDelay = { upd: 900, banner: 250 }; });
    await page.keyboard.type("@upd");
    await page.getByText("Searching…").waitFor();
    await page.waitForFunction(() => (window as any).taskCalls.length === 1);
    for (let n = 0; n < 3; n++) await page.keyboard.press("Backspace");
    await page.keyboard.type("banner");
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).waitFor();
    await page.waitForTimeout(1000);
    expect(await mentionList(page).getByRole("option").allTextContents()).toHaveLength(1);
    // Typed quickly, it asks once.
    expect(await page.evaluate(() => (window as any).taskCalls.filter((c: any) => c.q?.startsWith("b")).length)).toBeLessThanOrEqual(2);
    await draft(page).fill("");
    await page.keyboard.type("@zzz");
    await page.locator(".pc-suggest").getByText("Nothing matches.").waitFor();
    expect(await mentionList(page).count()).toBe(0);
    await draft(page).fill("");
    await page.evaluate(() => { (window as any).failTasks = true; });
    await page.keyboard.type("@cursor");
    await page.locator(".pc-suggest").getByText("Some results could not be loaded.").waitFor();
    expect(await mentionList(page).getByRole("option").count()).toBe(1);
    // Nothing found: Enter sends the text as it is.
    await draft(page).fill("");
    await page.keyboard.type("meet @home");
    await page.locator(".pc-suggest").getByText("Some results could not be loaded.").waitFor();
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await askedTexts(page)).toEqual(["meet @home"]);
  });
}, 30_000);

browserTest("menus_an_email_opens_nothing_and_a_held_enter_never_sends", async () => {
  await inMenus(async page => {
    await page.keyboard.type("mail me@example.com ");
    await page.waitForTimeout(250);
    expect(await mentionList(page).count()).toBe(0);
    expect(await page.evaluate(() => (window as any).taskCalls.length)).toBe(0);
    await draft(page).fill("");
    await page.keyboard.type("look at @banner");
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).waitFor();
    await page.keyboard.down("Enter"); await page.keyboard.down("Enter"); await page.keyboard.down("Enter"); await page.keyboard.up("Enter");
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    expect(await askedTexts(page)).toEqual([]);
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
  });
}, 30_000);

browserTest("menus_a_command_held_or_pressed_once_runs_once_and_a_restored_draft_opens_no_menu", async () => {
  await inMenus(async page => {
    await page.keyboard.type("/su"); await page.keyboard.press("Escape");
    await page.evaluate(() => { (window as any).failNextAsk = "The daily limit is reached."; });
    await page.keyboard.press("Enter");
    await page.getByText("The daily limit is reached.").first().waitFor();
    expect(await draft(page).inputValue()).toBe("/su");
    expect(await commandList(page).count()).toBe(0);
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await askedTexts(page)).toEqual(["/su"]);
    expect(await summaries(page)).toEqual([]);
  });
}, 30_000);

browserTest("menus_work_by_touch", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 375, height: 780 }, hasTouch: true });
    await open(page, built, MENUS);
    await openSheet(page);
    await transcript(page).getByText(A).waitFor();
    await page.keyboard.type("@banner");
    const row = mentionList(page).getByRole("option", { name: "Fix updater banner" });
    await row.waitFor();
    expect((await row.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    const box = (await page.locator(".pc-suggest").boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(0); expect(box.x + box.width).toBeLessThanOrEqual(375); expect(box.y).toBeGreaterThanOrEqual(0);
    await row.tap();
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    await focused(page, "#assistant-draft");
  } finally { await browser.close(); }
}, 30_000);

browserTest("menus_the_plus_menu_starts_a_mention", async () => {
  await inMenus(async page => {
    await page.keyboard.type("Compare");
    await page.getByRole("button", { name: "Conversation options" }).click();
    await page.getByRole("menuitem", { name: "Mention a task, agent or repository" }).click();
    await mentionList(page).getByRole("option").first().waitFor();
    expect(await draft(page).inputValue()).toBe("Compare @");
    await focused(page, "#assistant-draft");
  });
}, 30_000);

browserTest("menus_mentions_belong_to_the_chats_draft_on_both_faces", async () => {
  await inMenus(async page => {
    await mention(page, "banner", "Fix updater banner");
    await page.keyboard.type("half");
    await choose(page, "Why reviews pile up");
    await transcript(page).getByText(B).waitFor();
    expect(await pills(page).count()).toBe(0);
    await fullView(page);
    await column(page).getByRole("button", { name: "What needs me today" }).click();
    await transcript(page).getByText(A).waitFor();
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    expect(await draft(page).inputValue()).toBe("@banner half");
    await backToSheet(page);
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    // A refused question comes back with them.
    await page.evaluate(() => { (window as any).failNextAsk = "The daily limit is reached."; });
    await draft(page).focus();
    await page.keyboard.press("Enter");
    await page.getByText("The daily limit is reached.").first().waitFor();
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    expect(await draft(page).inputValue()).toBe("@banner half");
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await sentMentions(page)).toEqual([[{ kind: "task", id: "t-1" }]]);
    expect(await pills(page).count()).toBe(0);
  });
}, 40_000);

browserTest("menus_mentions_typed_before_a_new_chat_is_named_and_its_follow_ups_keep_theirs", async () => {
  await inMenus(async page => {
    await page.keyboard.type("/new"); await page.keyboard.press("Enter");
    await page.evaluate(() => { (window as any).askDelay = 700; });
    await ask(page, "first");
    await mention(page, "banner", "Fix updater banner");
    await page.keyboard.type("second"); await page.keyboard.press("Enter");
    await queueCards(page).getByText("With Fix updater banner").waitFor();
    expect(await pills(page).count()).toBe(0);
    await mention(page, "curs", "Cursor");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    // The draft joined the named chat, pills and all.
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.waitForTimeout(200);
    expect(await pillNames(page)).toEqual(["Cursor"]);
    await page.evaluate(() => { (window as any).askDelay = 0; });
    await finish(page, "turn-1");
    await page.waitForFunction(() => (window as any).asked.length === 2);
    expect(await sentMentions(page)).toEqual([undefined, [{ kind: "task", id: "t-1" }]]);
    expect(await askedTexts(page)).toEqual(["first", "@banner second"]);
  });
}, 40_000);

browserTest("menus_a_summary_lets_the_user_carry_on_and_a_question_meanwhile_is_asked_once_after_it", async () => {
  await inMenus(async page => {
    await page.evaluate(() => { const w = window as any; w.summaryDelay = 900; w.summaryResults = [{ summarised: false, reason: "The assistant is still answering in this chat." }]; });
    await page.keyboard.type("/su"); await page.keyboard.press("Enter");
    await summaryNote(page).getByText("Summarising this chat.").waitFor();
    await page.keyboard.type("/su");
    await commandList(page).getByText("It is being summarised now.").waitFor();
    await page.keyboard.press("Escape");
    await draft(page).fill("what is next?");
    await page.keyboard.press("Enter");
    await queueCards(page).getByText("Queued · sends when the summary is done").waitFor();
    expect(await queueCards(page).getByRole("button", { name: "Send now" }).isDisabled()).toBe(true);
    expect(await askedTexts(page)).toEqual([]);
    await page.waitForFunction(() => (window as any).asked.length === 1, undefined, { timeout: 8000 });
    // "Still answering" was tried once more.
    expect(await summaries(page)).toEqual([{ id: "conv-a" }, { id: "conv-a" }]);
    await page.waitForTimeout(400);
    expect(await askedTexts(page)).toEqual(["what is next?"]);
  });
}, 30_000);

browserTest("menus_a_refused_summary_says_why_and_leaving_the_chat_does_not_stop_it", async () => {
  await inMenus(async page => {
    await page.evaluate(() => { const w = window as any; w.summaryResults = [{ summarised: false, reason: "oc has no capacity left." }]; });
    await page.keyboard.type("/su"); await page.keyboard.press("Enter");
    await summaryNote(page).getByText("Not summarised: oc has no capacity left.").waitFor();
    await page.evaluate(() => { const w = window as any; w.summaryDelay = 900; w.contexts["conv-b"] = { used: 100, max: 200, estimated: false }; });
    await page.keyboard.type("/su"); await page.keyboard.press("Enter");
    await summaryNote(page).getByText("Summarising this chat.").waitFor();
    await choose(page, "Why reviews pile up");
    await transcript(page).getByText(B).waitFor();
    expect(await summaryNote(page).getByText("Summarising this chat.").count()).toBe(0);
    await page.waitForFunction(() => document.querySelector("[data-assistant-announcer]")!.textContent!.includes("Older messages are summarised."));
    // The other chat's figure is untouched.
    expect(await agentPill(page).textContent()).toContain("context 50%");
    await choose(page, "What needs me today");
    await summaryNote(page).getByText("Older messages are summarised.").waitFor();
  });
}, 30_000);

browserTest("meter_shows_the_live_figure_in_the_sheets_pill_and_says_when_it_is_an_estimate", async () => {
  await inMenus(async page => {
    // No figure yet: no meter.
    expect(await agentPill(page).textContent()).not.toContain("context");
    await page.evaluate(() => { const w = window as any; w.assistantStatus = { ...w.assistantStatus, account: "claude-digest", cli: "claude-code" }; document.dispatchEvent(new Event("visibilitychange")); w.contexts["conv-b"] = { used: 76000, max: 200000, estimated: false }; });
    await choose(page, "Why reviews pile up");
    await transcript(page).getByText(B).waitFor();
    await page.waitForFunction(() => document.querySelector(".pc-assistant-pill--agent")?.textContent?.includes("context 38%"));
    expect(await agentPill(page).evaluate(el => (el as HTMLElement).innerText.replace(/\s+/g, " ").trim())).toBe("Claude Code · context 38%");
    expect(await agentPill(page).getAttribute("aria-label")).toBe("Where this chat runs: Claude Code, context 38%");
    await focused(page, "#assistant-draft");
    await ask(page, "What needs me today?");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.evaluate(() => (window as any).sendFrame("turn-1", { context: { used: 13000, max: 32000, estimated: true } }));
    await page.waitForFunction(() => document.querySelector(".pc-assistant-pill--agent")?.textContent?.includes("context about 41%"));
    // Another chat does not inherit it.
    await choose(page, "What needs me today");
    await transcript(page).getByText(A).waitFor();
    expect(await agentPill(page).textContent()).not.toContain("context");
  });
}, 30_000);

browserTest("meter_in_the_full_view_sits_in_the_right_panel_and_a_summary_clears_it", async () => {
  await inFullView(`${PLACES}&menus`, async page => {
    await transcript(page).getByText(A).waitFor();
    const aside = page.getByRole("complementary", { name: "This chat" });
    await aside.getByText("OpenCode").waitFor();
    expect(await aside.getByRole("meter").count()).toBe(0);
    await draft(page).focus();
    await ask(page, "What needs me today?");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    const frame = (context: unknown) => page.evaluate(c => (window as any).sendFrame("turn-1", { context: c }), context);
    await frame({ used: 12160, max: 32000, estimated: true });
    await aside.getByText("about 38% used (estimated)").waitFor();
    await frame({ used: 76000, max: 200000, estimated: false });
    await aside.getByText("38% used · 76k of 200k tokens").waitFor();
    const meter = aside.getByRole("meter", { name: "Context window used" });
    expect(await meter.getAttribute("aria-valuenow")).toBe("38");
    expect(await meter.getAttribute("aria-valuetext")).toBe("38% used · 76k of 200k tokens");
    expect(await meter.locator(".pc-meter__pace").evaluate(el => (el as HTMLElement).style.getPropertyValue("--pace"))).toBe("90");
    // The full view says it once, here.
    expect(await agentPill(page).textContent()).not.toContain("context");
    await frame({ used: 500, max: 200, estimated: false });
    await page.waitForFunction(() => document.querySelector('[role="meter"][aria-label="Context window used"]')?.getAttribute("aria-valuenow") === "100");
    // Not while it answers; once it has ended, the summary clears the figure.
    expect(await aside.getByRole("button", { name: "Summarise now" }).count()).toBe(0);
    await finish(page, "turn-1");
    await aside.getByRole("button", { name: "Summarise now" }).click();
    await summaryNote(page).getByText("Older messages are summarised.").waitFor();
    expect(await aside.getByRole("meter").count()).toBe(0);
  });
}, 30_000);

// Editing the question, on both faces.
for (const face of ["sheet", "full view"] as const) browserTest(`menus_text_is_edited_where_the_caret_is_in_the_${face.replace(" ", "_")}`, async () => {
  await (face === "sheet" ? inMenus : (body: (page: Page) => Promise<void>) => inFullView(MENUS, async page => { await transcript(page).getByText(A).waitFor(); await body(page); }))(async page => {
    const select = (from: number, to = from) => draft(page).evaluate((el: HTMLInputElement, [a, b]) => { el.focus(); el.setSelectionRange(a!, b!); }, [from, to]);
    const now = () => draft(page).evaluate((el: HTMLInputElement) => `${el.value.slice(0, el.selectionStart!)}|${el.value.slice(el.selectionEnd!)}`);
    await focused(page, "#assistant-draft");
    await page.keyboard.type("Why did  fail");
    await select(8);
    await page.keyboard.type("ban");
    expect(await now()).toBe("Why did ban| fail");
    await page.keyboard.press("Backspace"); await page.keyboard.press("Backspace");
    expect(await now()).toBe("Why did b| fail");
    await page.keyboard.press("Home"); await page.keyboard.press("Delete"); await page.keyboard.type("w");
    expect(await now()).toBe("w|hy did b fail");
    await select(4, 7);
    await page.keyboard.type("does");
    expect(await now()).toBe("why does| b fail");
    // Copied and pasted in the middle, then taken back.
    await select(0, 3);
    await page.keyboard.press("ControlOrMeta+c");
    await select(9);
    await page.keyboard.press("ControlOrMeta+v");
    expect(await now()).toBe("why does why|b fail");
    await page.keyboard.press("ControlOrMeta+z");
    expect(await draft(page).inputValue()).toBe("why does b fail");
    await page.keyboard.press("ControlOrMeta+Shift+z");
    expect(await draft(page).inputValue()).toBe("why does whyb fail");
    // A mention in the middle of a sentence, and everything after it untouched.
    await draft(page).fill("Why did  fail");
    await select(8);
    await page.keyboard.type("@banner");
    expect(await now()).toBe("Why did @banner| fail");
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).waitFor();
    await page.keyboard.press("Enter");
    expect(await now()).toBe("Why did @banner |fail");
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    await page.keyboard.type("to ");
    expect(await now()).toBe("Why did @banner to |fail");
    // Choosing did not cut the typing off from undo.
    await page.keyboard.press("ControlOrMeta+z");
    expect(await draft(page).inputValue()).not.toContain("to fail");
    expect(await page.evaluate(() => (window as any).asked.length)).toBe(0);
  });
}, 40_000);

for (const face of ["sheet", "full_view"] as const) browserTest(`menus_a_menu_is_hidden_and_not_forgotten_while_the_field_is_left_in_the_${face}`, async () => {
  const body = async (page: Page) => {
    const open = page.locator(".pc-suggest");
    // As switching to another window and back does.
    const leave = async () => { await draft(page).evaluate(el => el.blur()); await open.waitFor({ state: "detached", timeout: 3000 }); };
    const back = () => draft(page).evaluate(el => el.focus());
    await focused(page, 'input[aria-label="Ask pacer"]');
    await page.evaluate(() => { (window as any).taskDelay = { zzq: 60_000 }; });
    await page.keyboard.type("x @zzq");
    await open.getByText("Searching…").waitFor();
    await leave(); await back();
    await page.keyboard.press("Enter");
    await page.waitForTimeout(150);
    expect(await askedTexts(page)).toEqual([]);
    expect(await draft(page).inputValue()).toBe("x @zzq");
    await open.getByText("Searching…").waitFor();
    // A list of commands comes back too, and a row of either can be clicked.
    await draft(page).fill(""); await page.keyboard.type("/su");
    await commandList(page).waitFor();
    await leave(); await back();
    await commandList(page).waitFor();
    await draft(page).fill(""); await page.keyboard.type("y @upd");
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).waitFor();
    await leave(); await back();
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).click();
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    await open.waitFor({ state: "detached" });
    // One closed with Escape stays closed, so Enter sends.
    await draft(page).fill(""); await page.keyboard.type("z @upd");
    await mentionList(page).waitFor();
    await page.keyboard.press("Escape");
    await open.waitFor({ state: "detached" });
    await leave(); await back();
    await page.waitForTimeout(200);
    expect(await open.count()).toBe(0);
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await askedTexts(page)).toEqual(["z @upd"]);
  };
  if (face === "sheet") await inMenus(body); else await inFullView(MENUS, async page => { await transcript(page).getByText(A).waitFor(); await body(page); });
}, 30_000);

browserTest("menus_enter_never_sends_while_the_menu_is_still_searching", async () => {
  await inMenus(async page => {
    await page.evaluate(() => { (window as any).taskDelay = { upd: 900, zzz: 900 }; });
    await page.keyboard.type("Why did @upd");
    await page.keyboard.press("Enter"); // before the search has even been asked for
    await page.getByText("Searching…").waitFor();
    await page.keyboard.press("Enter"); await page.keyboard.press("Shift+Enter");
    expect(await askedTexts(page)).toEqual([]);
    expect(await draft(page).inputValue()).toBe("Why did @upd");
    // Held from before the results: it chooses nothing either.
    await page.keyboard.down("Enter");
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).waitFor();
    await page.keyboard.down("Enter");
    expect(await pills(page).count()).toBe(0);
    await page.keyboard.up("Enter");
    // With results listed every Enter chooses, Shift or not.
    await page.keyboard.press("Shift+Enter");
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    expect(await askedTexts(page)).toEqual([]);
    // Nothing found, for certain: Enter sends.
    await page.keyboard.type("@zzz"); await page.keyboard.press("Enter");
    expect(await askedTexts(page)).toEqual([]);
    await page.locator(".pc-suggest").getByText("Nothing matches.").waitFor();
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await askedTexts(page)).toEqual(["Why did @upd @zzz"]);
    await finish(page, "turn-1");
    await page.getByRole("button", { name: "Stop answer" }).waitFor({ state: "detached" });
    // Escape is the way out of a search that takes long; without a menu Shift+Enter sends, as Enter does.
    await page.evaluate(() => { (window as any).taskDelay = { slow: 60_000 }; });
    await page.keyboard.type("@slow");
    await page.getByText("Searching…").waitFor();
    await page.keyboard.press("Escape"); await page.keyboard.press("Shift+Enter");
    await page.waitForFunction(() => (window as any).asked.length === 2);
  });
}, 30_000);

browserTest("menus_a_chosen_mention_keeps_the_text_around_it_and_does_not_reopen", async () => {
  await inMenus(async page => {
    const caret = (at: number) => draft(page).evaluate((el: HTMLInputElement, n) => { el.focus(); el.setSelectionRange(n, n); }, at);
    const closed = async () => { await page.waitForTimeout(250); expect(await page.locator(".pc-suggest").count()).toBe(0); };
    // The word and comma after the caret are not part of it.
    await page.keyboard.type("Compare banner, then report");
    await caret(8);
    await page.keyboard.type("@ban");
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).click();
    expect(await draft(page).inputValue()).toBe("Compare @ban banner, then report");
    await draft(page).fill("()"); await caret(1);
    await page.keyboard.type("@cli");
    await mentionList(page).getByRole("option", { name: "Update the CLI check" }).click();
    expect(await draft(page).inputValue()).toBe("(@cli)");
    // Nothing typed after "@": the kind of thing it is, never its title.
    await draft(page).fill("");
    for (const [group, text] of [["Tasks", "@task "], ["Agents", "@task @agent "], ["Repositories", "@task @agent @repository "]] as const) {
      await page.keyboard.type("@");
      const row = mentionList(page).getByRole("group", { name: group }).getByRole("option").first();
      await row.waitFor(); await row.click();
      expect(await draft(page).inputValue()).toBe(text);
    }
    // Neither the arrow keys, a click, nor taking the space away reopens a chosen one.
    await page.keyboard.press("ArrowLeft"); await page.keyboard.press("ArrowLeft"); await closed();
    await draft(page).click({ position: { x: 14, y: 10 } }); await closed();
    await page.keyboard.press("End"); await page.keyboard.press("Backspace"); await closed();
    await page.keyboard.type(" why?"); await closed();
    for (let n = 0; n < 5; n++) await page.keyboard.press("Backspace");
    await closed();
    // Text typed before it does not either.
    await page.keyboard.press("Home"); await page.keyboard.type("Is "); await page.keyboard.press("End");
    await page.keyboard.type(" x"); await page.keyboard.press("Backspace"); await page.keyboard.press("Backspace"); await closed();
    // Editing it does.
    await page.keyboard.press("Backspace");
    await page.locator(".pc-suggest").waitFor();
    await page.keyboard.press("Escape");
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => (window as any).asked.length === 1);
    expect(await askedTexts(page)).toEqual(["Is @task @agent @repositor"]);
  });
}, 40_000);

browserTest("menus_follow_an_input_methods_composition_and_its_keys_are_its_own", async () => {
  await inMenus(async page => {
    const cdp = await page.context().newCDPSession(page);
    const compose = async (...steps: string[]) => { for (const text of steps) await cdp.send("Input.imeSetComposition", { text, selectionStart: text.length, selectionEnd: text.length }); };
    await page.evaluate(() => { const w = window as any; w.menuTasks.unshift({ id: "t-vn", title: "Việc cần làm", state: "done", updatedAt: w.menuTasks[0].updatedAt }); });
    // A whole word stays composed until it ends, as with Telex ("vieecj") on macOS and most Android keyboards.
    await page.keyboard.type("Xem @");
    await compose("v", "vi", "vie", "viê", "việ", "việc");
    await mentionList(page).getByRole("option", { name: "Việc cần làm" }).waitFor();
    expect(await highlighted(page)).toContain("Việc cần làm");
    expect(await draft(page).inputValue()).toBe("Xem @việc");
    // Its keys neither choose, send, move nor close.
    for (const key of ["ArrowDown", "Enter", "Escape", "Tab"]) await page.evaluate(k => {
      for (const init of [{ key: k, isComposing: true }, { key: "Process", keyCode: 229 }, { key: k, keyCode: 229 }]) document.querySelector("#assistant-draft")!.dispatchEvent(new KeyboardEvent("keydown", { ...init, bubbles: true, cancelable: true } as any));
    }, key);
    await page.keyboard.press("Enter");
    await page.keyboard.press("Escape");
    await page.waitForTimeout(100);
    expect(await page.locator(".pc-aurora").getAttribute("data-state")).toBe("open");
    expect(await askedTexts(page)).toEqual([]);
    expect(await pills(page).count()).toBe(0);
    await cdp.send("Input.insertText", { text: "việc" });
    expect(await draft(page).inputValue()).toBe("Xem @việc");
    await mentionList(page).getByRole("option", { name: "Việc cần làm" }).waitFor();
    // Enter that ended a composition in WebKit comes after it, still as 229.
    await page.evaluate(() => document.querySelector("#assistant-draft")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode: 229, bubbles: true, cancelable: true } as any)));
    expect(await pills(page).count()).toBe(0);
    await page.keyboard.press("Enter");
    expect(await pillNames(page)).toEqual(["Việc cần làm"]);
    expect(await draft(page).inputValue()).toBe("Xem @việc ");
    // A tone mark the keyboard adds on its own ("codex" in Telex) does not hide an agent, nor a command.
    await page.keyboard.type("@");
    await compose("c", "co", "cod", "code", "codẽ");
    await mentionList(page).getByRole("option", { name: "Codex" }).first().waitFor();
    await cdp.send("Input.insertText", { text: "codẽ" });
    await draft(page).fill("");
    await page.keyboard.type("/");
    await compose("r", "re", "ré");
    expect(await commandList(page).getByRole("option").allTextContents()).toEqual([expect.stringContaining("/resume")]);
    await cdp.send("Input.insertText", { text: "ré" });
    // Tapped while the word is still composed.
    await draft(page).fill("");
    await page.keyboard.type("@");
    await compose("b", "ba", "ban");
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).click();
    expect((await pillNames(page)).at(-1)).toBe("Fix updater banner");
    expect((await draft(page).inputValue()).trim()).toBe("@ban");
    expect(await askedTexts(page)).toEqual([]);
  });
}, 30_000);

browserTest("menus_composition_events_alone_neither_close_the_menu_nor_lose_the_text", async () => {
  await inFullView(MENUS, async page => {
    await transcript(page).getByText(A).waitFor();
    await page.keyboard.type("x @ fail");
    await draft(page).evaluate((el: HTMLInputElement) => {
      el.setSelectionRange(3, 3);
      el.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    });
    for (const word of ["b", "ba", "ban"]) await draft(page).evaluate((el: HTMLInputElement, w) => {
      el.setRangeText(w, 3, 3 + w.length - 1, "end");
      el.dispatchEvent(new CompositionEvent("compositionupdate", { bubbles: true, data: w }));
      el.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true, data: w, inputType: "insertCompositionText" }));
    }, word);
    await mentionList(page).getByRole("option", { name: "Fix updater banner" }).waitFor();
    expect(await draft(page).evaluate((el: HTMLInputElement) => [el.value, el.selectionStart])).toEqual(["x @ban fail", 6]);
    await draft(page).evaluate((el: HTMLInputElement) => el.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "ban" })));
    await page.waitForTimeout(100);
    expect(await mentionList(page).count()).toBe(1);
    await page.keyboard.press("Enter");
    expect(await pillNames(page)).toEqual(["Fix updater banner"]);
    expect(await draft(page).inputValue()).toBe("x @ban fail");
  });
}, 30_000);

browserTest("menus_the_highlight_stays_when_results_arrive_and_a_held_enter_goes_no_further", async () => {
  await inMenus(async page => {
    await page.evaluate(() => { (window as any).taskDelay = { "": 600 }; });
    await page.keyboard.type("@");
    await mentionList(page).getByRole("option").first().waitFor();
    for (let n = 0; n < 3; n++) await page.keyboard.press("ArrowDown");
    const before = await highlighted(page);
    await mentionList(page).getByRole("group", { name: "Tasks" }).waitFor();
    expect(await highlighted(page)).toBe(before);
    expect(await page.evaluate(() => (window as any).repoCalls)).toBe(1);
    await draft(page).fill("");
    // A repository registered meanwhile is there the next time.
    await page.keyboard.type("@api");
    await page.waitForFunction(() => (window as any).repoCalls === 2);
    await draft(page).fill("");
    // Holding Enter on /resume opens the list and chooses no chat in it.
    await page.keyboard.type("/resume");
    await page.keyboard.down("Enter");
    await focused(page, ".pc-assistant-chats__panel, .pc-assistant-chats__panel *");
    await page.keyboard.down("Enter"); await page.keyboard.down("Enter");
    await page.waitForTimeout(100);
    expect(await menu(page).count()).toBe(1);
    await page.keyboard.up("Enter");
    await page.keyboard.press("Enter");
    await menu(page).waitFor({ state: "detached" });
  });
}, 30_000);

browserTest("menus_pills_in_a_chat_about_one_task_say_they_may_not_be_read", async () => {
  await inMenus(async page => {
    await mention(page, "banner", "Fix updater banner");
    const note = page.getByText("This chat looks at one task, so pacer may not be able to read these.");
    expect(await note.count()).toBe(0);
    await page.keyboard.press("Escape");
    await page.evaluate(() => { location.hash = "#/tasks/t-20261028-101010-ab12"; });
    await page.getByRole("button", { name: "Open assistant" }).click();
    await note.waitFor();
    await pills(page).getByRole("button", { name: "Remove Fix updater banner" }).click();
    await note.waitFor({ state: "detached" });
  });
}, 30_000);

browserTest("meter_is_in_the_full_views_pill_while_its_right_panel_is_closed", async () => {
  const setup = async (page: Page) => {
    await page.evaluate(() => { const w = window as any; w.contexts["conv-b"] = { used: 76000, max: 200000, estimated: false }; });
    // The chats panel where there is room for it, else the chats menu.
    if (await column(page).count()) await column(page).getByRole("button", { name: "Why reviews" }).click(); else await choose(page, "Why reviews");
    await transcript(page).getByText(B).waitFor();
  };
  const meters = (page: Page) => page.getByRole("meter", { name: "Context window used" }).count();
  // No room for the panels at this width.
  await inFullView(MENUS, async page => {
    await setup(page);
    await page.waitForFunction(() => document.querySelector(".pc-assistant-pill--agent")?.textContent?.includes("context 38%"));
    expect(await meters(page)).toBe(0);
    expect(await agentPill(page).getAttribute("aria-label")).toContain("context 38%");
    expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth)).toBe(true);
  }, { width: 1000, height: 800 });
  await inFullView(MENUS, async page => {
    await setup(page);
    await page.getByRole("meter", { name: "Context window used" }).waitFor();
    expect(await agentPill(page).textContent()).not.toContain("context");
    const toggle = page.getByRole("button", { name: "Toggle right panel" });
    await toggle.click();
    await page.waitForFunction(() => document.querySelector(".pc-assistant-pill--agent")?.textContent?.includes("context 38%"));
    expect(await meters(page)).toBe(0);
    await page.getByRole("button", { name: "Toggle right panel" }).click();
    await page.getByRole("meter", { name: "Context window used" }).waitFor();
    expect(await agentPill(page).textContent()).not.toContain("context");
    // Wanted, but without room for the panels: the figure is in the pill until the window is wide enough again.
    await page.setViewportSize({ width: 1000, height: 800 });
    await page.waitForFunction(() => document.querySelector(".pc-assistant-pill--agent")?.textContent?.includes("context 38%"));
    expect(await meters(page)).toBe(0);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.getByRole("meter", { name: "Context window used" }).waitFor();
    expect(await agentPill(page).textContent()).not.toContain("context");
  });
}, 40_000);

browserTest("menus_screenshots", async () => {
  const dir = process.env.PACER_SHOTS_DIR;
  if (!dir) return;
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const [name, viewport] of [["1440", { width: 1440, height: 900 }], ["375", { width: 375, height: 780 }]] as const) for (const colorScheme of ["light", "dark"] as const) {
      const page = await browser.newPage({ viewport, colorScheme });
      const shot = async (what: string) => { await page.waitForTimeout(350); await page.screenshot({ path: `${dir}/${what}-${name}-${colorScheme}.png` }); };
      await open(page, built, `${PLACES}&menus`);
      await page.evaluate(() => { const w = window as any; w.checked = true; w.contexts = { "conv-a": { used: 76000, max: 200000, estimated: false } }; w.chats[0].account = "claude-digest"; w.assistantStatus = { ...w.assistantStatus, account: "claude-digest", cli: "claude-code" }; });
      await openSheet(page);
      await transcript(page).getByText(A).waitFor();
      await page.waitForFunction(() => document.querySelector(".pc-assistant-pill--agent")?.textContent?.includes("38%"));
      await shot("meter-sheet");
      await page.keyboard.type("/su"); await page.keyboard.press("Backspace"); await page.keyboard.press("Backspace");
      await commandList(page).waitFor(); await page.keyboard.press("ArrowDown"); await shot("slash");
      await draft(page).fill("");
      await mention(page, "banner", "Fix updater banner"); await mention(page, "curs", "Cursor");
      await page.keyboard.type("Why did it fail? "); await shot("pills");
      await page.keyboard.type("@upd"); await mentionList(page).getByRole("option").first().waitFor(); await shot("mentions");
      await page.keyboard.press("Escape");
      await page.evaluate(() => { location.hash = "#/assistant"; });
      await page.getByRole("button", { name: "Collapse assistant" }).waitFor();
      await shot("full");
      await page.evaluate(() => { (window as any).summaryDelay = 1500; });
      await draft(page).fill(""); await page.keyboard.type("/"); await commandList(page).waitFor(); await shot("full-slash");
      await page.keyboard.type("su"); await page.keyboard.press("Enter"); await summaryNote(page).getByText("Summarising this chat.").waitFor(); await shot("summarising");
      await page.close();
    }
  } finally { await browser.close(); }
}, 120_000);

// D3: the status can arrive between the sheet's render and its focus, which takes the notice away just before it would be focused.
browserTest("assistant_focuses_the_composer_whenever_its_status_arrives", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (let delay = 1; delay <= 61; delay += 4) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      await page.addInitScript(ms => { (window as any).statusDelay = ms; }, delay);
      await open(page, built, "?latescreen");
      await page.getByRole("button", { name: "Open assistant" }).waitFor();
      await page.evaluate(() => { const h = document.querySelector<HTMLElement>("h1,h2")!; h.tabIndex = -1; h.focus(); });
      await page.keyboard.press("Meta+j");
      await focused(page, 'input[aria-label="Ask pacer"]').catch(async () => { throw new Error(`status after ${delay} ms: focus on ${await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 80))}`); });
      await page.close();
    }
  } finally { await browser.close(); }
}, 60_000);

browserTest("assistant_notice_holds_focus_only_until_the_reader_moves_and_again_after_reopening", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  const notice = "[data-assistant-refusal]";
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await page.addInitScript(() => { (window as any).statusDelay = 4000; });
    await open(page, built);
    await page.getByRole("button", { name: "Open assistant" }).waitFor();
    // Closed and opened again while the status is still out: nothing left from the first time decides where focus goes.
    await page.keyboard.press("Meta+j"); await focused(page, notice);
    await page.getByRole("button", { name: "Close assistant" }).click();
    await page.evaluate(() => { const b = [...document.querySelectorAll<HTMLElement>("#main-content button")].find(b => b.textContent === "Sample action")!; b.id = "sample"; b.focus(); });
    await page.keyboard.press("Meta+j"); await focused(page, notice);
    // A screen reader moves focus without a key or a press: the status then leaves it there.
    await page.evaluate(() => document.getElementById("sample")!.focus());
    await page.locator(notice).waitFor({ state: "detached", timeout: 8000 });
    await page.waitForTimeout(300);
    expect(await page.evaluate(() => document.activeElement?.id)).toBe("sample");
  } finally { await browser.close(); }
}, 30_000);

// D3 on a cold start: the sheet opens, then a lazy screen arrives and claims its heading, and the service's status is late.
browserTest("assistant_keeps_focus_when_a_lazy_screen_mounts_or_status_arrives_after_it_opened", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const [order, statusDelay] of [["screen after open", 400], ["screen after open", 0], ["screen after the composer is focused", 0], ["mutation after open", 300], ["mutations as the status arrives", 900]] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      await page.addInitScript(delay => { (window as any).statusDelay = delay; }, statusDelay);
      await open(page, built, "?latescreen");
      await page.getByRole("button", { name: "Open assistant" }).waitFor();
      if (order === "mutation after open") { await page.evaluate(() => (window as any).showScreen()); await page.waitForTimeout(200); }
      await page.keyboard.press("Meta+j");
      if (order === "screen after the composer is focused") { await focused(page, 'input[aria-label="Ask pacer"]'); await page.waitForTimeout(400); await page.evaluate(() => (window as any).showScreen()); }
      else if (order === "screen after open") await page.evaluate(() => (window as any).showScreen());
      else if (order === "mutation after open") await page.evaluate(() => (window as any).mutateScreen());
      // Until the status is in, focus is on the sheet's notice; the notice then goes, which leaves focus on the body for a moment.
      else await page.evaluate(() => { const w = window as any; w.showScreen(); const end = Date.now() + 1200; (function again() { w.mutateScreen?.(); if (Date.now() < end) setTimeout(again, 4); })(); });
      await page.waitForTimeout(1300);
      await page.waitForFunction(() => document.activeElement?.matches('input[aria-label="Ask pacer"]'), undefined, { timeout: 2000 }).catch(async () => { throw new Error(`${order}/${statusDelay}: focus on ${await page.evaluate(() => { const a = document.activeElement as HTMLElement; return `${a?.tagName} ${a?.id} ${a?.className} open=${document.querySelector(".pc-aurora")?.getAttribute("data-state")}`; })}`); });
      await page.close();
    }
  } finally { await browser.close(); }
}, 40_000);

// The full view is the expanded sheet (AssistantFull board): Expand and Collapse in the sheet's header, ⇧⌘E, panels on the aurora.
const sheet = (page: Page) => page.locator(".pc-aurora");
const isFull = (page: Page) => page.evaluate(() => !!document.querySelector(".pc-aurora--max"));

browserTest("assistant_expand_and_collapse_keep_the_draft_focus_and_running_turn", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await ask(page, "first");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await draft(page).fill("still typing");
    const composer = await draft(page).elementHandle();
    // The shortcut, pressed while typing, expands in place: same field, still focused, same caret, the turn still followed.
    await page.keyboard.press("Meta+Shift+e");
    await page.waitForFunction(() => !!document.querySelector(".pc-aurora--max"));
    expect(await composer!.evaluate(el => el.isConnected && el === document.activeElement)).toBe(true);
    expect(await draft(page).inputValue()).toBe("still typing");
    await page.getByRole("button", { name: "Stop answer" }).waitFor();
    await page.keyboard.press("Meta+Shift+e");
    await page.waitForFunction(() => !document.querySelector(".pc-aurora--max"));
    expect(await composer!.evaluate(el => el.isConnected && el === document.activeElement)).toBe(true);
    // The buttons do the same, and hand focus back to the composer.
    await page.getByRole("button", { name: "Expand assistant" }).click();
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await isFull(page)).toBe(true);
    await page.getByRole("button", { name: "Collapse assistant" }).click();
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await streams(page)).toEqual(["turn-1"]);
    expect(await page.evaluate(() => (window as any).aborted)).toEqual([]);
    await finish(page, "turn-1");
    await transcript(page).getByText("Three tasks need you.").last().waitFor();
    expect(await draft(page).inputValue()).toBe("still typing");
    // The shortcut is the registry's, shown in the tooltip on keyboard focus.
    await page.getByRole("button", { name: "Expand assistant" }).focus();
    await page.keyboard.press("Shift+Tab"); await page.keyboard.press("Tab");
    await expect(page.getByRole("tooltip").filter({ hasText: "Expand to the full view" }).textContent()).resolves.toContain("⇧⌘E");
  });
}, 40_000);

browserTest("assistant_escape_collapses_the_full_view_before_closing_and_the_size_is_remembered", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await fullView(page);
    await page.keyboard.press("Escape");
    await page.waitForFunction(() => !document.querySelector(".pc-aurora--max"));
    expect(await sheet(page).getAttribute("data-state")).toBe("open");
    await page.keyboard.press("Escape");
    expect(await sheet(page).getAttribute("data-state")).toBe("closed");
    // Collapsing was the last choice: the sheet opens collapsed; once expanded, it opens expanded, after a reload too.
    await page.keyboard.press("Meta+j");
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await isFull(page)).toBe(false);
    await page.keyboard.press("Meta+Shift+e");
    await page.keyboard.press("Meta+j");
    expect(await sheet(page).getAttribute("data-state")).toBe("closed");
    expect(await page.evaluate(() => JSON.parse(localStorage.getItem("pacer.assistant.view")!).expanded)).toBe(true);
    await page.keyboard.press("Meta+j");
    await column(page).waitFor();
    await focused(page, 'input[aria-label="Ask pacer"]');
    expect(await isFull(page)).toBe(true);
    // ⇧⌘E on a closed sheet opens it expanded.
    await page.keyboard.press("Escape");
    await page.waitForFunction(() => !document.querySelector(".pc-aurora--max"));
    await page.keyboard.press("Escape");
    await page.waitForFunction(() => document.querySelector(".pc-aurora")?.getAttribute("data-state") === "closed");
    await page.keyboard.press("Meta+Shift+e");
    await column(page).waitFor();
    await focused(page, 'input[aria-label="Ask pacer"]');
  });
}, 40_000);

browserTest("assistant_full_view_panels_hide_and_show_and_keep_focus", async () => {
  await inSheet("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    await fullView(page);
    const details = page.getByRole("complementary", { name: "This chat" });
    await details.waitFor();
    // The page's own side panels are not shown beside the full view.
    expect(await page.evaluate(() => [...document.querySelectorAll(".pc-body > .pc-side-panel")].every(el => getComputedStyle(el).display === "none"))).toBe(true);
    await page.getByRole("button", { name: "Hide chats" }).click();
    await column(page).waitFor({ state: "detached" });
    // Hidden, the chats are the menu in the header.
    await pill(page).click();
    await menu(page).getByRole("button", { name: "Why reviews" }).click();
    await transcript(page).getByText(B).waitFor();
    await page.getByRole("button", { name: "Show chats" }).click();
    await column(page).waitFor();
    await page.getByRole("button", { name: "Hide chat details" }).click();
    await details.waitFor({ state: "detached" });
    await page.getByRole("button", { name: "Show chat details" }).click();
    await details.waitFor();
    // ⌘B hides the chats from inside them; focus goes to the toggle that stays in the header.
    await column(page).getByLabel("Find a chat").focus();
    await page.keyboard.press("Meta+b");
    await column(page).waitFor({ state: "detached" });
    await focused(page, 'button[aria-label^="Chats:"]');
    await page.keyboard.press("Meta+b");
    await column(page).waitFor();
    await page.keyboard.press("Alt+Meta+b");
    await details.waitFor({ state: "detached" });
    // Remembered with the size.
    expect(await page.evaluate(() => JSON.parse(localStorage.getItem("pacer.assistant.view")!))).toEqual({ expanded: true, chats: true, details: false });
    // A tooltip opened by keyboard focus closes on Escape and on blur; a click leaves none open.
    await page.getByRole("button", { name: "Show chat details" }).click();
    await page.mouse.move(5, 5);
    await page.waitForTimeout(150);
    expect(await page.getByRole("tooltip").count()).toBe(0);
    const toggle = page.getByRole("button", { name: "Hide chat details" });
    await toggle.focus(); await page.keyboard.press("Shift+Tab"); await page.keyboard.press("Tab");
    const tip = page.getByRole("tooltip").filter({ hasText: "Hide chat details" });
    await tip.waitFor();
    await page.keyboard.press("Escape");
    await tip.waitFor({ state: "detached" });
    await page.keyboard.press("Shift+Tab"); await page.keyboard.press("Tab");
    await tip.waitFor();
    await page.keyboard.press("Shift+Tab");
    await tip.waitFor({ state: "detached" });
  });
}, 40_000);

browserTest("assistant_full_view_lays_out_at_1440_1024_and_375_and_the_scope_list_stays_in_view", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const width of [1440, 1024, 375]) {
      const page = await browser.newPage({ viewport: { width, height: width === 375 ? 780 : 900 } });
      await open(page, built, "?hold&chats");
      await page.evaluate(() => { location.hash = "#/assistant"; });
      await draft(page).waitFor();
      await transcript(page).getByText(A).waitFor();
      const panels = await page.locator(".pc-aurora__panel").count();
      // Panels only with room for them; the chats menu otherwise. At 375 px it is the one-column sheet.
      expect(panels, `${width}`).toBe(width >= 1100 ? 2 : 0);
      expect(await isFull(page), `${width}`).toBe(width >= 768);
      if (width < 1100) await pill(page).waitFor();
      if (width >= 1100) {
        const [list, log, side] = await Promise.all([column(page).boundingBox(), transcript(page).boundingBox(), page.getByRole("complementary", { name: "This chat" }).boundingBox()]);
        expect(log!.x).toBeGreaterThanOrEqual(list!.x + list!.width);
        expect(side!.x).toBeGreaterThanOrEqual(log!.x + log!.width);
        // Inset from the edges, on the aurora.
        const area = (await page.locator(".pc-aurora").boundingBox())!;
        expect(list!.x).toBeGreaterThan(area.x); expect(side!.x + side!.width).toBeLessThan(area.x + area.width);
      }
      expect(await page.evaluate(() => document.scrollingElement!.scrollWidth <= document.scrollingElement!.clientWidth), `${width}`).toBe(true);
      // The context list opens where it can be seen, above the composer, inside the window and above the status bar.
      await page.getByRole("button", { name: /Change context/ }).click();
      const list = page.locator(".pc-choice-picker__popover");
      await list.waitFor();
      const box = (await list.boundingBox())!, floor = await page.evaluate(() => document.querySelector(".pc-statusbar, .pc-bottom-bar")?.getBoundingClientRect().top ?? innerHeight);
      expect(box.y, `${width}`).toBeGreaterThanOrEqual(0);
      expect(box.y + box.height, `${width}`).toBeLessThanOrEqual(Math.min(floor, width === 375 ? 780 : 900));
      await page.close();
    }
  } finally { await browser.close(); }
}, 60_000);

browserTest("assistant_change_of_size_moves_only_with_motion_allowed", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const reducedMotion of ["no-preference", "reduce"] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion });
      await open(page, built);
      await openSheet(page);
      const props = await sheet(page).evaluate(el => [getComputedStyle(el).transitionProperty, getComputedStyle(el).transitionDuration]);
      if (reducedMotion === "reduce") expect(props[1]).toBe("0s");
      else { expect(props[0]).toContain("height"); expect(props[1]).not.toBe("0s"); }
      await page.getByRole("button", { name: "Expand assistant" }).click();
      // Under reduced motion the full size is there at once.
      if (reducedMotion === "reduce") expect(await sheet(page).evaluate(el => el.getBoundingClientRect().height)).toBeGreaterThan(700);
      await page.close();
    }
  } finally { await browser.close(); }
}, 30_000);

// F2: the chat on screen is marked in the frosted chats panel by more than a tint: an inset bar of at least 3:1, in both themes.
browserTest("assistant_full_view_marks_the_current_chat_visibly_on_the_frosted_panel", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const colorScheme of ["light", "dark"] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, colorScheme });
      await open(page, built, "?hold&chats");
      await page.evaluate(() => { location.hash = "#/assistant"; });
      await column(page).locator('[aria-current="true"]').waitFor();
      const bar = await column(page).locator('[aria-current="true"]').evaluate(el => {
        const shadow = getComputedStyle(el).boxShadow, panel = getComputedStyle(el.closest(".pc-aurora__panel")!).backgroundColor;
        return { shadow, panel };
      });
      expect(bar.shadow, colorScheme).toContain("inset");
      // rgb(r, g, b) from the shadow; color(srgb r g b / a) from the glass, a colour mix (its alpha is close to 1 and ignored).
      const parse = (s: string) => { const srgb = /color\(srgb ([\d.]+) ([\d.]+) ([\d.]+)/.exec(s); return srgb ? srgb.slice(1, 4).map(v => parseFloat(v) * 255) : (/rgba?\(([^)]+)\)/.exec(s)?.[1] ?? "").split(",").map(v => parseFloat(v)); };
      const lum = (c: number[]) => c.slice(0, 3).map(v => { const x = v / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4; }).reduce((s, v, i) => s + v * [.2126, .7152, .0722][i]!, 0);
      const [a, b] = [lum(parse(bar.shadow)), lum(parse(bar.panel))].sort((x, y) => y - x);
      expect((a! + .05) / (b! + .05), colorScheme).toBeGreaterThanOrEqual(3);
      await page.close();
    }
  } finally { await browser.close(); }
}, 30_000);

// F3: where a press does not focus a button (WebKit), the tooltip still shows when the keyboard reaches it later.
browserTest("assistant_tooltip_shows_on_keyboard_focus_after_a_press_that_did_not_focus", async () => {
  await inFullView("?hold&chats", async page => {
    await transcript(page).getByText(A).waitFor();
    const toggle = page.getByRole("button", { name: "Hide chat details" });
    // A press with no focus, as WebKit does for a button.
    await toggle.evaluate(el => { el.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })); el.dispatchEvent(new PointerEvent("pointerup", { bubbles: true })); });
    await page.getByRole("button", { name: "Collapse assistant" }).focus();
    await page.keyboard.press("Shift+Tab");
    await focused(page, '[aria-label="Hide chat details"]');
    await page.getByRole("tooltip").filter({ hasText: "Hide chat details" }).waitFor({ timeout: 2000 });
  });
}, 30_000);

// F4: the size and panels are remembered for the next open; a sheet already open in another window keeps its size.
browserTest("assistant_size_from_another_window_applies_at_the_next_open_only", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const [one, two] = [await context.newPage(), await context.newPage()];
    for (const page of [one, two]) { await open(page, built, "?hold&chats"); await openSheet(page); }
    await one.keyboard.press("Meta+Shift+e");
    await one.waitForFunction(() => !!document.querySelector(".pc-aurora--max"));
    await two.waitForTimeout(500);
    expect(await two.evaluate(() => !!document.querySelector(".pc-aurora--max"))).toBe(false);
    expect(await two.evaluate(() => (document.querySelector(".pc-work") as HTMLElement).inert)).toBe(false);
    // Closed and opened again, window two takes the remembered size.
    await two.keyboard.press("Escape");
    await two.keyboard.press("Meta+j");
    await two.waitForFunction(() => !!document.querySelector(".pc-aurora--max"));
  } finally { await browser.close(); }
}, 30_000);

// R1: a panel change in this window keeps this window's size, whatever another window stored since.
browserTest("assistant_panel_toggle_keeps_this_windows_size_after_another_window_collapses", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const [one, two] = [await context.newPage(), await context.newPage()];
    // Window two opens at the size window one chose: both are in the full view.
    for (const page of [one, two]) { await open(page, built, "?hold&chats"); await openSheet(page); if (!await isFull(page)) await page.keyboard.press("Meta+Shift+e"); await column(page).waitFor(); }
    await one.keyboard.press("Meta+Shift+e");
    await one.waitForFunction(() => !document.querySelector(".pc-aurora--max"));
    await two.getByRole("button", { name: "Hide chats" }).click();
    await column(two).waitFor({ state: "detached" });
    await two.waitForTimeout(300);
    expect(await two.evaluate(() => !!document.querySelector(".pc-aurora--max"))).toBe(true);
    // What is stored is the last choice of each: window one's size and window two's panels.
    expect(await two.evaluate(() => JSON.parse(localStorage.getItem("pacer.assistant.view")!))).toEqual({ expanded: false, chats: false, details: true });
  } finally { await browser.close(); }
}, 30_000);

// R2: ⇧⌘E pressed right after Escape collapses the full view opened from its address is not undone by the navigation back.
browserTest("assistant_expand_right_after_an_escape_collapse_from_the_address_stays_expanded", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (let run = 0; run < 3; run++) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      await open(page, built, "?hold&chats");
      await page.evaluate(() => { location.hash = "#/assistant"; });
      await column(page).waitFor();
      await draft(page).focus();
      await page.keyboard.press("Escape");
      await page.keyboard.press("Meta+Shift+e");
      await page.waitForTimeout(400);
      expect(await page.evaluate(() => !!document.querySelector(".pc-aurora--max")), `run ${run}`).toBe(true);
      await column(page).waitFor({ timeout: 2000 });
      await page.close();
    }
  } finally { await browser.close(); }
}, 40_000);

// R3: Escape collapses the full view opened from its address; ⌘J twice at once then closes and reopens the sheet, even while
// the address is still on its way back to the page.
browserTest("assistant_two_shortcut_presses_right_after_an_escape_collapse_reopen_the_sheet", async () => {
  const built = await build();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (let run = 0; run < 6; run++) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      await open(page, built, "?hold&chats");
      await page.evaluate(() => { location.hash = "#/assistant"; });
      await column(page).waitFor();
      await draft(page).focus();
      await page.keyboard.press("Escape");
      await page.keyboard.press("Meta+j");
      await page.keyboard.press("Meta+j");
      await page.waitForTimeout(400);
      expect(await page.evaluate(() => [location.hash, document.querySelector(".pc-aurora")?.getAttribute("data-state")]), `run ${run}`).toEqual(["#/dispatch", "open"]);
      await page.close();
    }
  } finally { await browser.close(); }
}, 60_000);
