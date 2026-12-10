/** The Canvas routes: #/canvas, #/canvas/<project>, #/canvas/<project>/<board>. */
import { expect, test } from "bun:test";
import { hrefFor, primaryFor, resolveRoute, routes, titleFor, type Route } from "../app/src/router";

const q = { repo: null, scope: null };
const route = (hash: string) => resolveRoute(hash) as Route;

test("the three canvas hrefs parse and print round-trip", () => {
  const cases: [string, Route][] = [
    ["#/canvas", { name: "canvas", query: q }],
    ["#/canvas/cnv_abcdefghij", { name: "canvas", id: "cnv_abcdefghij", query: q }],
    ["#/canvas/cnv_abcdefghij/sign-in-a", { name: "canvas", id: "cnv_abcdefghij", board: "sign-in-a", query: q }],
  ];
  for (const [hash, parsed] of cases) {
    expect(route(hash)).toEqual(parsed);
    const target = parsed.name === "canvas" ? routes.canvas(parsed.id, parsed.board) : null;
    expect(hrefFor(target!)).toBe(hash);
    expect(route(hrefFor(target!))).toEqual(parsed);
  }
});

test("canvas hrefs keep the work scope and encode their parts", () => {
  expect(hrefFor(routes.canvas("cnv_abcdefghij", "a b"), { repo: "acme/web", scope: null })).toBe("#/canvas/cnv_abcdefghij/a%20b?repo=acme%2Fweb");
  expect(route("#/canvas/cnv_abcdefghij/a%20b?repo=acme%2Fweb")).toEqual({ name: "canvas", id: "cnv_abcdefghij", board: "a b", query: { repo: "acme/web", scope: null } });
  // A board needs a project; without one it is dropped.
  expect(routes.canvas(undefined, "a")).toEqual({ name: "canvas" });
});

test("an undecodable part or an extra segment does not open the canvas", () => {
  expect(route("#/canvas/%E0%A4%A").name).toBe("dispatch");
  expect(route("#/canvas/cnv_abcdefghij/a/b").name).toBe("dispatch");
});

test("the canvas route lights the Canvas rail entry and titles the page", () => {
  expect(primaryFor(route("#/canvas/cnv_abcdefghij"))).toBe("canvas");
  expect(titleFor(route("#/canvas"))).toBe("Canvas");
});

test("a first-time person reaches the canvas before setup is finished: Canvas is not sent to the setup checklist", () => {
  // Setup not finished: other screens still go to the checklist, the canvas opens.
  expect(resolveRoute("#/canvas", false)).toEqual({ name: "canvas", query: q });
  expect(resolveRoute("#/canvas/cnv_abcdefghij", false)).toEqual({ name: "canvas", id: "cnv_abcdefghij", query: q });
  expect(resolveRoute("#/tasks", false)).toEqual({ redirect: "#/setup" });
  // The canvas's "Open run" (choosing a variant) opens that run's page; the list of runs still waits for setup.
  expect(resolveRoute("#/runs/run_abcdefghij", false)).toMatchObject({ name: "runs", id: "run_abcdefghij" });
  expect(resolveRoute("#/runs", false)).toEqual({ redirect: "#/setup" });
  // While the first setup check is in flight the canvas does not wait for it either.
  expect(resolveRoute("#/canvas", null)).toEqual({ name: "canvas", query: q });
});
