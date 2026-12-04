import { answerNoteSchema, questionAnswerTypeSchema, questionBlocksSchema, questionInputSchema, questionOptionSchema } from "@pacer/protocol-schema/client/params/workflow-question-schema";
export { NOTE_MAX, NOTE_TOO_LONG, answerNoteSchema, questionAnswerTypeSchema, questionBlocksSchema, questionInputSchema, questionOptionSchema } from "@pacer/protocol-schema/client/params/workflow-question-schema";
// Zod bounds for structured workflow questions (Phase 4).
import { z } from "zod";
import { CoreError } from "../core/errors";



export type QuestionOption = z.infer<typeof questionOptionSchema>;



export type QuestionAnswerType = z.infer<typeof questionAnswerTypeSchema>;



export type QuestionBlocks = z.infer<typeof questionBlocksSchema>;



export type QuestionInput = z.infer<typeof questionInputSchema>;

/** Answer payload bounds: answer ≤ 2000 (core task.answer); note ≤ 4000. */



/** Strip C0/C1 controls (keep tab/LF/CR) so notes stay text, not terminal noise. */
export function sanitizeAnswerNote(note: string): string {
  return note.replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F]/g, "");
}



/** Answer payload bounds: answer ≤ 2000 (core task.answer); note ≤ 4000. */
export const questionAnswerInputSchema = z.strictObject({
  answer: z.string().min(1).max(2000),
  note: answerNoteSchema.optional(),
  expectRev: z.number().int(),
});

/** Validate answer text against the question's answerType / options. */
export function validateQuestionAnswer(
  answerType: QuestionAnswerType,
  answer: string,
  options?: Array<{ value: string }>,
): void {
  const values = (options ?? []).map(o => o.value);
  switch (answerType) {
    case "yes_no": {
      const normalized = answer.trim().toLowerCase();
      if (normalized !== "yes" && normalized !== "no") {
        throw new CoreError("invalid_input", "yes_no answers must be yes or no");
      }
      return;
    }
    case "single":
    case "approve_revise":
      if (values.length > 0 && !values.includes(answer)) {
        throw new CoreError("invalid_input", `answer must be one of: ${values.join(", ")}`);
      }
      return;
    case "multi": {
      const parts = answer.split(",").map(s => s.trim()).filter(Boolean);
      if (values.length > 0 && parts.some(p => !values.includes(p))) {
        throw new CoreError("invalid_input", `each multi answer must be one of: ${values.join(", ")}`);
      }
      return;
    }
    case "text":
      return;
  }
}

export type QuestionAnswerInput = z.infer<typeof questionAnswerInputSchema>;
