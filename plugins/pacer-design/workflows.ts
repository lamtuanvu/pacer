// The design workflow as the host reads it (`workflow.definitions`): one template with the default two variants and, because the frame has
// no per-branch condition and a definition cannot see a run's input, two more definitions that differ only in their branch list.
import dataMarkersMd from "../pacer-dev/prompts/data-markers.md" with { type: "text" };
import openPrMd from "../pacer-dev/prompts/open-pr.md" with { type: "text" };
import questionsMd from "../pacer-dev/prompts/questions.md" with { type: "text" };
import reviseMd from "../../crates/design/assets/prompts/revise.md" with { type: "text" };
import systemMd from "../../crates/design/assets/prompts/system.md" with { type: "text" };
import variantMd from "../../crates/design/assets/prompts/variant.md" with { type: "text" };
import critiqueMd from "../../crates/design/assets/prompts/critique.md" with { type: "text" };
import designYaml from "../../crates/design/assets/workflows/design.yaml" with { type: "text" };

export type WorkflowPage = { name: string; version: number; source: string; prompts: Record<string, string> };

/** The prompt files by their path in the workflow source; each opens with the data-marker rules every prompt carries. */
export const PROMPTS: Record<string, string> = Object.fromEntries(Object.entries<string>({
  "prompts/system.md": systemMd, "prompts/variant.md": variantMd, "prompts/critique.md": critiqueMd, "prompts/revise.md": reviseMd
}).map(([path, body]) => [path, `${dataMarkersMd}\n\n${body}`]).concat([["prompts/open-pr.md", `${dataMarkersMd}\n\n${questionsMd}\n\n${openPrMd}`]]));

/** Variant counts the person can start: the definition name for each. */
export const VARIANT_DEFINITIONS = { 1: "design-single", 2: "design", 3: "design-three" } as const;

const BRANCHES_LINE = "    branches: [a, b]\n";

/** The template with another branch list and its own id and title. */
export function withBranches(source: string, name: string, title: string, branches: string[]): string {
  if (!source.includes(BRANCHES_LINE)) throw new Error("design.yaml lost its branches line");
  return source
    .replace("id: pacer-design/design\n", `id: pacer-design/${name}\n`)
    .replace("title: Design\n", `title: ${title}\n`)
    .replace(BRANCHES_LINE, `    branches: [${branches.join(", ")}]\n`);
}

/** Stable page order; one workflow per reply, `next` is the following page's `name@version`. */
export const PAGES: WorkflowPage[] = [
  { name: "design", version: 1, source: designYaml, prompts: PROMPTS },
  { name: "design-single", version: 1, source: withBranches(designYaml, "design-single", "Design, one variant", ["a"]), prompts: PROMPTS },
  { name: "design-three", version: 1, source: withBranches(designYaml, "design-three", "Design, three variants", ["a", "b", "c"]), prompts: PROMPTS },
];

const keyOf = (page: WorkflowPage): string => `${page.name}@${page.version}`;

export function pageAfter(after: string | undefined): { page: WorkflowPage; next?: string } | undefined {
  const index = after === undefined || after === "" ? 0 : PAGES.findIndex(page => keyOf(page) === after);
  const page = PAGES[index];
  if (index < 0 || !page) return undefined;
  const following = PAGES[index + 1];
  return { page, ...(following ? { next: keyOf(following) } : {}) };
}
