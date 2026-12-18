import type { BoardEntry } from "../../../src/canvas/schema";
import type { AcceptFile } from "./accept";

/**
 * The build brief of one approved board. It names files by project-relative path only, so it carries no machine path.
 * `components` are the names of the system's component examples.
 */
/** Agent-written text on one line, without the characters that would open code or a heading. */
const plain = (text: string): string => text.replace(/[`\r\n]+/g, " ").replace(/\s+/g, " ").trim().slice(0, 200);

export function briefMarkdown(project: { name: string }, board: Pick<BoardEntry, "id" | "file" | "title" | "viewport">, accept: AcceptFile, system: { rulesPath: string; tokensPath: string }, components: readonly string[] = []): string {
  const tokens = [...new Set(accept.points.flatMap(p => p.tokens))].sort();
  const lines = [
    `# Build brief: ${plain(board.title)} (${plain(project.name)})`,
    "",
    "## What to build",
    `Build the screen of the approved board \`${board.id}\` as the product's real UI, at ${accept.viewport.w}px wide, ${accept.theme} theme. The board is the specification of layout, colour, type and spacing. Do not copy its markup if the product has components for it.`,
    "",
    "## The board",
    `Open \`${board.file}\` in the canvas project. Approved content hash: \`${accept.hash}\`. If the board changes, this brief is out of date: ask for a new handoff.`,
    "",
    "## Design system",
    `- Tokens: \`${system.tokensPath}\`. Use token values, never new literals.`,
    `- Rules: \`${system.rulesPath}\`.`,
    components.length ? `- Components to reuse: ${components.map(c => `\`${c}\``).join(", ")}.` : "- Components: none are defined; keep to the tokens.",
    tokens.length ? `- Tokens the board uses: ${tokens.map(t => `\`${t}\``).join(", ")}.` : "- No token matched the board's values exactly.",
    "",
    "## Acceptance",
    `\`handoff/${board.id}.accept.json\` lists ${accept.points.length} measurable points: for each, a selector, the text (or \`any\` for dynamic content), and the expected colours, font, sizes, radius, padding and gap. Tolerances: lengths within 1px; colours equal as 8-bit sRGB; font weight exact; font family compared on its first name, ignoring case.`,
    "",
    "## Check your work",
    `Serve the built screen on a loopback address (\`http://127.0.0.1:<port>/\` or \`http://localhost:<port>/\`), then run the \`verify\` tool of pacer-design with the project, the board \`${board.id}\` and that URL. It reports each missing element and each value that differs. Verification never changes your code.`,
    "",
  ];
  return lines.join("\n");
}
