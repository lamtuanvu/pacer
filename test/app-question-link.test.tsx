// A question that links to a canvas project shows "Open canvas" above the answer controls; a project that is not open disables the link
// with its reason and leaves answering alone; a question without a link renders as before.
import { expect, test } from "bun:test";
import { renderToString } from "preact-render-to-string";
import { linkOf, questionFromAttention, questionFromEntity } from "../app/src/data/runs";
import { CANVAS_NOT_OPEN, QuestionForm, type QuestionFormQuestion } from "../app/src/ds/QuestionForm";
import { canvasIsClosed } from "../app/src/screens/runs/run-shared";
import type { AttentionItem } from "../src/attention/types";

const base: QuestionFormQuestion = {
  id: "q_1", runId: "run_1", text: "Approve these designs, or ask for a revise?", answerType: "approve_revise", rev: 2,
  options: [{ value: "approve" }, { value: "revise" }],
};
const html = (question: QuestionFormQuestion) => renderToString(<QuestionForm question={question} onSubmit={() => {}} />);

test("an open canvas shows an Open canvas link to its route, above the answer controls", () => {
  const out = html({ ...base, link: { canvas: "cnv_ABC123" } });
  expect(out).toContain('href="#/canvas/cnv_ABC123"');
  expect(out).toContain("Open canvas");
  expect(out).not.toContain(CANVAS_NOT_OPEN);
  expect(out.indexOf("Open canvas")).toBeLessThan(out.indexOf('role="radiogroup"'));
  expect(out.indexOf("Approve these designs")).toBeLessThan(out.indexOf("Open canvas"));
});

test("a canvas that is not open disables the link with its reason, and answering still works", () => {
  const out = html({ ...base, link: { canvas: "cnv_ABC123", closed: true } });
  expect(out).toContain(CANVAS_NOT_OPEN);
  expect(out).toContain('aria-disabled="true"');
  expect(out).not.toContain("#/canvas/");
  expect(out).toContain('role="radiogroup"');
  expect(out).toContain("Submit answer");
  expect(out).not.toMatch(/Submit answer[^>]*disabled=""[^>]*>/); // the submit button is not disabled by the link
});

test("a question without a link renders exactly as before", () => {
  const plain = html(base);
  expect(plain).not.toContain("pc-question-form__link");
  expect(plain).not.toContain("Open canvas");
  expect(html({ ...base, link: undefined })).toBe(plain);
  // The link block is the only difference.
  expect(html({ ...base, link: { canvas: "cnv_ABC123" } }).replace(/<p class="pc-question-form__link">.*?<\/p>/, "")).toBe(plain);
});

test("only a canvas store id becomes a link: the data layer drops anything else", () => {
  expect(linkOf({ canvas: "cnv_ABC123" })).toEqual({ canvas: "cnv_ABC123" });
  for (const bad of [null, "cnv_ABC123", {}, { canvas: 4 }, { canvas: "../x" }, { canvas: "cnv_a/b" }, { canvas: "javascript:alert(1)" }, { canvas: "cnv_" }]) expect(linkOf(bad), JSON.stringify(bad)).toBeUndefined();
  const entity = questionFromEntity({ id: "q_1", rev: 1, answerType: "approve_revise", text: "t", link: { canvas: "cnv_ABC123" } }, "run_1");
  expect(entity?.link).toEqual({ canvas: "cnv_ABC123" });
  expect(Object.keys(questionFromEntity({ id: "q_1", rev: 1, answerType: "text", text: "t" }, "run_1")!)).not.toContain("link");
  const item = { run: { id: "run_1" }, title: "t", question: { id: "q_1", rev: 1, answerType: "text", text: "t", link: { canvas: "cnv_ABC123" } } } as unknown as AttentionItem;
  expect(questionFromAttention(item)?.link).toEqual({ canvas: "cnv_ABC123" });
});

test("a canvas is closed only when the project list was read and lacks it", () => {
  expect(canvasIsClosed([{ id: "cnv_A" }], "cnv_A")).toBe(false);
  expect(canvasIsClosed([{ id: "cnv_A" }], "cnv_B")).toBe(true);
  expect(canvasIsClosed([], "cnv_B")).toBe(true);
  expect(canvasIsClosed(null, "cnv_B")).toBe(false);
});

test("N2: while a revision is in progress the question says so and Approve cannot be submitted", () => {
  const out = html({ ...base, link: { canvas: "cnv_ABC123", revisionPending: true }, recommended: "approve" });
  expect(out).toContain("Revision in progress");
  expect(out).toContain("Approval waits until the author has answered the comments");
  expect(out).toMatch(/<button[^>]*disabled[^>]*>[^<]*Submit answer/);
  const idle = html({ ...base, link: { canvas: "cnv_ABC123" }, recommended: "approve" });
  expect(idle).not.toContain("Revision in progress");
  expect(idle).not.toMatch(/<button[^>]*disabled[^>]*>[^<]*Submit answer/);
});
