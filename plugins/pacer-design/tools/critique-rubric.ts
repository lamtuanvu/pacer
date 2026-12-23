import rubric from "../../../crates/design/assets/rubric.md" with { type: "text" };

/** The areas a critic scores, in the rubric's order: the keys of `result.scores`. */
export const RUBRIC_AREAS: string[] = [...rubric.matchAll(/^## (.+)$/gm)].map(m => m[1]!);

/**
 * `critique-rubric {}`: the rubric text and the shape the critic answers in. `result` is an empty example of it:
 * `scores` maps each area to 1 to 5, `issues` lists what to change, each naming its board and, when there is one, the element selector.
 */
export async function critiqueRubric(): Promise<{ rubric: string; areas: string[]; result: { scores: Record<string, number>; issues: { board: string; selector?: string; note: string }[] } }> {
  return { rubric, areas: RUBRIC_AREAS, result: { scores: {}, issues: [] } };
}
