import { afterAll, beforeAll, expect, test } from "bun:test";
import { chromium, type Browser } from "playwright-core";
import { join } from "node:path";
import { mkdirSync } from "node:fs";
import { tmpDir } from "./helpers";

const browserPath = process.env.PACER_TEST_BROWSER;
const browserTest = test.skipIf(!browserPath);
let browser: Browser, server: ReturnType<typeof Bun.serve>;
const calls: string[] = [];
let refreshed = false;
let accountCount = 1;
let claudeOnly = false;
let listMode: "ok" | "fail" | "bare" = "ok";
let mode: "success" | "hold" | "fail" = "success";
let release: () => void = () => {};
let pending: Promise<void> = Promise.resolve();
const check = { action: "refresh", consentRequired: false, description: "Reads the provider's available usage source." };
// The popover renders the account's one usage record (ADR 0030); the raw reading is diagnostics only.
const usageState = (account: string, usedPct: number, source: string) => ({ scope: { account }, source, figure: { usedPct, window: "weekly", resetsAt: null },
  windows: [{ name: "weekly", usedPct, resetsAt: null, lengthS: 604800, paced: true, stale: false, verdict: "ON_PACE" }], limit: null, blockedRunners: [],
  observedAt: 1_799_999_900, freshness: "fresh", verdict: "ON_PACE", eligibility: { state: "eligible" }, spend: null, error: null });
const reading = (usedPct: number) => [{ name: "work", kind: "codex", usageCheck: check, usageState: usageState("work", usedPct, usedPct === 20 ? "session-log" : "provider-cli") }];

beforeAll(async () => {
  if (!browserPath) return;
  const out = tmpDir();
  const built = Bun.spawn([process.execPath, "build", "test/fixtures/usage-refresh-browser.tsx", "--target", "browser", "--outdir", out], { stdout: "pipe", stderr: "pipe" });
  if (await built.exited) throw Error(await new Response(built.stderr).text());
  const script = await Bun.file(join(out, "usage-refresh-browser.js")).text();
  const styles = (await Promise.all(["app/src/ds/tokens.css", "app/src/ds/components.css", "app/src/styles.css"].map(path => Bun.file(path).text()))).join("\n");
  server = Bun.serve({ port: 0, hostname: "127.0.0.1", async fetch(req) {
    const path = new URL(req.url).pathname;
    if (!path.startsWith("/ops/")) return new Response(`<html data-density="compact"><div id="root"></div><style>${styles}</style><script type="module">${script}</script>`, { headers: { "Content-Type": "text/html" } });
    const op = path.slice(5);
    calls.push(op);
    if (op === "account.list" && listMode === "fail") return Response.json({ code: "internal", message: "Service unavailable" }, { status: 500 });
    // A service older than the app sends rows without usageCheck.
    if (op === "account.list" && listMode === "bare") return Response.json([{ name: "work", kind: "codex", usageState: usageState("work", 20, "session-log") }]);
    if (op === "account.list" && claudeOnly) return Response.json([{ name: "personal", kind: "claude", usageCheck: { action: "probe", consentRequired: true, description: "Runs a small Claude Code task." },
      diagnostics: { owner: { kind: "login", shared: true } },
      usageState: usageState("personal", 20, "session-log") }]);
    if (op === "account.list") return Response.json(Array.from({ length: accountCount }, (_, index) => ({ ...reading(refreshed ? 35 : 20)[0], name: index ? `work-${index}` : "work" })));
    if (op === "limits.refresh") {
      if (mode === "hold") await pending;
      if (mode === "fail") return Response.json({ code: "internal", message: "Provider unavailable" }, { status: 500 });
      refreshed = true;
      return Response.json({ accounts: [{ account: "work", outcome: "updated" }] });
    }
    return Response.json({ code: "unknown_op", message: op }, { status: 404 });
  } });
  browser = await chromium.launch({ executablePath: browserPath, headless: true });
// The bundle build and the browser start are slow on a loaded machine; the tests keep their own limits.
}, 60_000);
afterAll(async () => { server?.stop(true); await browser?.close(); }, 60_000);

browserTest("Usage refresh calls the v3 operation and reloads the displayed reading", async () => {
  calls.length = 0; refreshed = false; mode = "success";
  const page = await browser.newPage();
  try {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(String(server.url));
    await page.getByRole("button", { name: /Usage details/ }).click();
    await page.getByText("20%", { exact: true }).waitFor();
    const refreshButton = page.getByRole("button", { name: "Refresh usage" });
    await page.getByRole("button", { name: "Close" }).focus();
    await page.keyboard.press("Shift+Tab");
    expect(await refreshButton.evaluate(element => document.activeElement === element)).toBe(true);
    expect(await refreshButton.evaluate(element => getComputedStyle(element).outlineStyle)).toBe("solid");
    const captures = process.env.PACER_USAGE_SCREENSHOT_DIR;
    if (captures) { mkdirSync(captures, { recursive: true }); await page.screenshot({ path: join(captures, "usage-before-refresh-1440.png") }); }
    await refreshButton.click();
    await page.getByRole("status").getByText("1 account updated.").waitFor();
    await page.getByText("35%", { exact: true }).waitFor();
    expect(calls).toEqual(["account.list", "limits.refresh", "account.list"]);
    expect(await page.getByText("Provider reading").count()).toBe(1);
    if (captures) await page.screenshot({ path: join(captures, "usage-after-refresh-1440.png") });
    await page.setViewportSize({ width: 375, height: 812 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
    if (captures) await page.screenshot({ path: join(captures, "usage-after-refresh-375.png") });
  } finally { await page.close(); }
}, 30_000);

browserTest("Usage offers no refresh when every account only reports through Claude Code sessions", async () => {
  calls.length = 0; claudeOnly = true;
  const page = await browser.newPage();
  try {
    await page.goto(String(server.url));
    await page.getByRole("button", { name: /Usage details/ }).click();
    const dialog = page.getByRole("dialog", { name: "Usage details" });
    // The fixture page declares no charset, so the separator is matched loosely.
    await dialog.getByText(/^Reported by Claude Code sessions .+ Shares a login with another account$/).waitFor();
    expect(await dialog.getByRole("button", { name: "Refresh usage" }).count()).toBe(0);
    expect(await dialog.getByRole("button", { name: "Close" }).count()).toBe(1);
    expect(calls).toEqual(["account.list"]);
  } finally { claudeOnly = false; await page.close(); }
}, 30_000);

browserTest("Usage says how to retry when accounts cannot be loaded, and offers no refresh it cannot back", async () => {
  const page = await browser.newPage();
  try {
    listMode = "fail";
    await page.goto(String(server.url));
    await page.getByRole("button", { name: /Usage details/ }).click();
    const dialog = page.getByRole("dialog", { name: "Usage details" });
    await dialog.getByRole("alert").getByText("Could not load usage. Close and open Usage to try again.").waitFor();
    expect(await dialog.getByRole("button", { name: "Refresh usage" }).count()).toBe(0);
    await dialog.getByRole("button", { name: "Close" }).click();
    // Rows without usageCheck still list their usage; refresh stays hidden because the app cannot tell it exists.
    listMode = "bare";
    await page.getByRole("button", { name: /Usage details/ }).click();
    await dialog.getByText("Codex session logs").waitFor();
    expect(await dialog.getByText("20%", { exact: true }).count()).toBe(1);
    expect(await dialog.getByRole("button", { name: "Refresh usage" }).count()).toBe(0);
  } finally { listMode = "ok"; await page.close(); }
}, 30_000);

browserTest("Usage refresh shows busy and error states without claiming an update", async () => {
  calls.length = 0; refreshed = false; mode = "hold";
  pending = new Promise(resolve => { release = resolve; });
  const page = await browser.newPage();
  try {
    await page.goto(String(server.url));
    await page.getByRole("button", { name: /Usage details/ }).click();
    const button = page.getByRole("button", { name: "Refresh usage" });
    await page.getByText("20%", { exact: true }).waitFor();
    await button.click();
    expect(await button.isDisabled()).toBe(true);
    expect(await button.getAttribute("aria-busy")).toBe("true");
    const icon = button.locator("svg");
    expect(await icon.evaluate(element => getComputedStyle(element).animationName)).toBe("pc-icon-spin");
    await page.emulateMedia({ reducedMotion: "reduce" });
    expect(await icon.evaluate(element => getComputedStyle(element).animationName)).toBe("none");
    await page.emulateMedia({ reducedMotion: "no-preference" });
    expect(calls.filter(op => op === "limits.refresh")).toHaveLength(1);
    mode = "fail"; release();
    await page.getByRole("alert").getByText("Could not refresh usage. Try again.").waitFor();
    expect(await button.isDisabled()).toBe(false);
    expect(await icon.evaluate(element => getComputedStyle(element).animationName)).toBe("none");
    expect(await page.getByText("1 account updated.").count()).toBe(0);
    expect(await page.getByText("20%", { exact: true }).count()).toBe(1);
  } finally { release(); await page.close(); }
}, 30_000);

for (const width of [1440, 375]) browserTest(`Usage header stays fixed and icon actions have names and tooltips at ${width}px`, async () => {
  accountCount = 24; refreshed = false; mode = "success";
  const page = await browser.newPage({ viewport: { width, height: 900 } });
  try {
    await page.goto(String(server.url));
    const trigger = page.getByRole("button", { name: /Usage details/ });
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Usage details" });
    await dialog.getByRole("region", { name: "work-23 usage", exact: true }).waitFor();
    const head = dialog.locator(".pc-usage-popover__head");
    expect((await head.boundingBox())!.height).toBe(44);
    for (const name of ["Refresh usage", "Close"]) {
      const button = dialog.getByRole("button", { name, exact: true });
      expect(await button.textContent()).toBe("");
      const box = (await button.boundingBox())!;
      expect([box.width, box.height]).toEqual([28, 28]);
      await button.focus();
      const tooltip = page.getByRole("tooltip", { name, exact: true });
      await tooltip.waitFor();
      expect(await button.getAttribute("aria-describedby")).toBe(await tooltip.getAttribute("id"));
    }
    await dialog.getByRole("button", { name: "Refresh usage", exact: true }).click();
    await dialog.locator(".pc-dialog-popover__body").getByRole("status").getByText("1 account updated.").waitFor();
    const before = (await head.boundingBox())!;
    const first = dialog.getByRole("region", { name: "work usage", exact: true });
    const firstY = (await first.boundingBox())!.y;
    const body = dialog.locator(".pc-dialog-popover__body");
    await body.evaluate(element => { element.scrollTop = element.scrollHeight; });
    expect(await body.evaluate(element => element.scrollTop)).toBeGreaterThan(0);
    expect((await first.boundingBox())!.y).toBeLessThan(firstY);
    expect(await head.boundingBox()).toEqual(before);
    expect(await dialog.evaluate(element => element.scrollTop)).toBe(0);
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
    expect(await trigger.evaluate(element => document.activeElement === element)).toBe(true);
    await trigger.click();
    await page.getByRole("button", { name: "Close", exact: true }).click();
    await dialog.waitFor({ state: "detached" });
  } finally { accountCount = 1; await page.close(); }
}, 30_000);
