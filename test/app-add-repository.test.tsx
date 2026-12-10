/** "Add a repository folder…" under a repository picker (New task): registers a folder with repo.add and selects it at once. */
import { afterEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { AddRepository } from "../app/src/screens/AddRepository";
import { domText, installDom, mount, tick, unmount, type TestDom } from "./app-setup-health-dom";

type Node = { childNodes: Node[]; nodeType: number; tagName: string; value?: string; l?: Record<string, (e: unknown) => void>; getAttribute(n: string): string | null };
const all = (root: unknown): Node[] => { const out: Node[] = []; const walk = (n: Node) => { if (n.nodeType === 1) out.push(n); n.childNodes.forEach(walk); }; walk(root as Node); return out; };
const text = (n: unknown) => domText(n as never);
async function fire(node: Node, type: string) {
  const ev = { type, target: node, currentTarget: node, defaultPrevented: false, preventDefault() {}, stopPropagation() {} };
  const slot = Object.keys(node.l ?? {}).find(k => [`${type}false`, `${type}true`].includes(k.toLowerCase()))!;
  await act(async () => { node.l![slot]!.call(node, ev); await tick(); });
  for (let i = 0; i < 3; i++) await act(async () => { await tick(); });
}
const button = (root: unknown, name: RegExp) => all(root).find(n => n.tagName === "button" && name.test(text(n)))!;
let dom: TestDom | null = null;
afterEach(async () => { if (dom) { await unmount(dom); dom.restore(); dom = null; } });

test("Add a repository folder… registers the pasted path and hands the new repository back; a refused folder says why", async () => {
  dom = installDom();
  const added: string[] = [], got: string[] = [];
  const add = async (path: string) => { added.push(path); if (path.endsWith("plain")) throw new Error("path is not a git repository: /work/plain"); return { key: "local:abc", label: "notes", path }; };
  await mount(dom, <AddRepository add={add} onAdded={repo => got.push(repo.key)} />);
  const root = dom.container as unknown;
  await fire(button(root, /^Add a repository folder…$/), "click");
  const input = all(root).find(n => n.tagName === "input")!;
  input.value = "relative"; await fire(input, "input");
  await fire(button(root, /^Add$/), "click");
  expect(text(root)).toContain("Paste the folder's full path, starting with /.");
  expect(added).toEqual([]);
  input.value = "/work/plain"; await fire(input, "input");
  await fire(button(root, /^Add$/), "click");
  expect(text(root)).toContain("path is not a git repository: /work/plain");
  input.value = "/work/notes/"; await fire(input, "input");
  await fire(button(root, /^Add$/), "click");
  expect(added.at(-1)).toBe("/work/notes");
  expect(got).toEqual(["local:abc"]);
  // Done: the field closes and the action is offered again.
  expect(all(root).some(n => n.tagName === "input")).toBe(false);
});

test("Enter in the path field adds; Enter on Cancel cancels and adds nothing", async () => {
  dom = installDom();
  const added: string[] = [];
  await mount(dom, <AddRepository add={async path => { added.push(path); return { key: "k", label: "l", path }; }} onAdded={() => {}} />);
  const root = dom.container as unknown;
  await fire(button(root, /^Add a repository folder…$/), "click");
  const input = all(root).find(n => n.tagName === "input")!;
  input.value = "/work/notes"; await fire(input, "input");
  const wrap = all(root).find(n => (n.getAttribute("class") ?? "").includes("pc-add-repo") && n.tagName === "div")!;
  const keydown = async (target: Node) => { const ev = { type: "keydown", key: "Enter", target, currentTarget: wrap, defaultPrevented: false, preventDefault() {}, stopPropagation() {} }; const slot = Object.keys(wrap.l ?? {}).find(k => k.toLowerCase().startsWith("keydown"))!; await act(async () => { wrap.l![slot]!.call(wrap, ev); await tick(); }); };
  await keydown(button(root, /^Cancel$/));
  expect(added).toEqual([]);
  await keydown(input);
  expect(added).toEqual(["/work/notes"]);
});
