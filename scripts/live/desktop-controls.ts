/** Accessibility driver for one running desktop process's main window, through the native control helper. */
import { writeFileSync } from "node:fs";
import { processIdentitySync } from "./control/lease";
import { nativeCommand } from "./control/desktop";
import { captureProblem } from "./capture-content";

const sleep = (ms: number) => Bun.sleep(ms);

type ControlElement = { ref: string; role: string; name: string; value?: string; actions: string[]; focused?: boolean; disabled?: boolean };

/** The named clickable control, once it is present and not disabled (including aria-disabled). */
export function readyControl(elements: ControlElement[], name: string): ControlElement | null {
  return elements.find(element => element.name === name && element.actions.includes("click") && !element.disabled && !["heading", "static text"].includes(element.role.toLowerCase())) ?? null;
}
export async function retryForeground(action: () => Promise<void>, pause: () => Promise<void> = () => sleep(300)): Promise<void> {
  for (let attempt = 0; attempt < 3; attempt++) {
    try { await action(); return; }
    catch (error) {
      if (!String(error).includes("foreground_changed") || attempt === 2) throw error;
      await pause();
    }
  }
}

export async function desktopControls(pid: number) {
  const identity = processIdentitySync(pid);
  if (!identity) throw Error("Desktop native identity unavailable");
  async function window() {
    const result = await nativeCommand({ command: "targets", pid, start_identity: identity!.start_identity });
    const target = result.windows.find((entry: any) => entry.title === "pacer") ?? result.windows[0];
    if (!target) throw Error("Desktop window unavailable");
    return target.window_id as string;
  }
  async function controls() {
    const window_id = await window();
    const result = await nativeCommand({ command: "inspect", pid, start_identity: identity!.start_identity, window_id });
    return { window_id, elements: result.elements as ControlElement[] };
  }
  async function activate() {
    await retryForeground(async () => {
      const window_id = await window();
      await nativeCommand({ command: "act", pid, start_identity: identity!.start_identity, window_id, action: { kind: "activate" } });
    });
  }
  async function key(key: string) {
    await retryForeground(async () => {
      const window_id = await window();
      await nativeCommand({ command: "act", pid, start_identity: identity!.start_identity, window_id, action: { kind: "activate" } });
      await nativeCommand({ command: "act", pid, start_identity: identity!.start_identity, window_id, action: { kind: "key", key } });
    });
  }
  async function scroll(delta_y: number) {
    await retryForeground(async () => {
      const window_id = await window();
      await nativeCommand({ command: "act", pid, start_identity: identity!.start_identity, window_id, action: { kind: "activate" } });
      await nativeCommand({ command: "act", pid, start_identity: identity!.start_identity, window_id, action: { kind: "scroll", delta_y } });
    });
  }
  async function texts() {
    const { elements } = await controls();
    return elements.flatMap(element => [element.name, element.value ?? ""]).filter(Boolean);
  }
  async function frame() {
    const window_id = await window();
    const result = await nativeCommand({ command: "capture", pid, start_identity: identity!.start_identity, window_id });
    return Buffer.from(result.png, "base64");
  }
  /** Writes a frame once it shows a rendered page in the expected theme; fails rather than record a blank one. */
  async function capture(path: string, theme: "light" | "dark", timeout = 15000) {
    let problem = "";
    const bytes = await waitFor(async () => {
      const bytes = await frame();
      problem = captureProblem(bytes, theme) ?? "";
      return problem ? null : bytes;
    }, timeout, "Capture did not show a rendered page").catch(error => { throw Error(`${String(error)}: ${problem}`); });
    writeFileSync(path, bytes, { flag: "wx", mode: 0o600 });
  }
  async function click(name: string) {
    for (let attempt = 0; attempt < 3; attempt++) {
      const window_id = await window();
      // Activating the window can start the page's confirm hold, so wait until
      // the control is enabled again after activation before clicking it.
      await activate();
      await sleep(300);
      let last: ControlElement[] = [];
      const item = await waitFor(async () => {
        last = (await controls()).elements;
        return readyControl(last, name);
      }, 5000, `Desktop control ${name} absent or disabled`).catch(() => {
        throw Error(`Desktop control ${name} absent or disabled: ${last.map(e => `${e.name}${e.disabled ? " (disabled)" : ""}`).filter(Boolean).slice(0, 30).join(", ")}`);
      });
      try {
        await nativeCommand({ command: "act", pid, start_identity: identity!.start_identity, window_id, action: { kind: "click", ref: item.ref } });
        return;
      } catch (error) {
        // The native driver checks foreground before delivering a click.
        if (!String(error).includes("foreground_changed") || attempt === 2) throw error;
      }
    }
  }
  return { activate, controls, click, key, scroll, texts, frame, capture };
}


export async function waitFor<T>(read: () => Promise<T | null>, timeout: number, message: string): Promise<T> {
  const end = Date.now() + timeout;
  let lastError: unknown;
  while (Date.now() < end) {
    try { const value = await read(); if (value !== null) return value; }
    catch (error) { lastError = error; }
    await sleep(250);
  }
  throw Error(`${message}${lastError ? `: ${String(lastError)}` : ""}`);
}
