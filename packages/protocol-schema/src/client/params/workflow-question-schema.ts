// Moved verbatim from src/workflow/question-schema.ts (A1b). The src module re-exports these names.
import { z } from "zod";

export const questionOptionSchema = z.strictObject({
  value: z.string().min(1),
  note: z.string().max(500).optional(),
});

export const questionAnswerTypeSchema = z.enum([
  "single",
  "multi",
  "text",
  "yes_no",
  "approve_revise",
]);

export const questionBlocksSchema = z.enum(["step", "branch", "nothing"]);

export const questionInputSchema = z.strictObject({
  // Aligned with core task.ask (1–1000); structured asks share the same bound.
  text: z.string().min(1).max(1000),
  answerType: questionAnswerTypeSchema,
  options: z.array(questionOptionSchema).max(12).optional(),
  recommended: z.string().min(1).optional(),
  blocks: questionBlocksSchema,
  artifact: z.string().min(1).optional(),
}).superRefine((value, ctx) => {
  if (value.recommended !== undefined) {
    const values = (value.options ?? []).map(o => o.value);
    if (!values.includes(value.recommended)) {
      ctx.addIssue({
        code: "custom",
        path: ["recommended"],
        message: "recommended must be one of the option values",
      });
    }
  }
  if ((value.answerType === "single" || value.answerType === "multi" || value.answerType === "approve_revise")
    && (value.options === undefined || value.options.length < 1)) {
    ctx.addIssue({
      code: "custom",
      path: ["options"],
      message: `${value.answerType} questions need at least one option`,
    });
  }
});

export const NOTE_MAX = 4000;

export const NOTE_TOO_LONG = "note must be at most 4000 characters";

export const answerNoteSchema = z.string().max(NOTE_MAX, NOTE_TOO_LONG);
