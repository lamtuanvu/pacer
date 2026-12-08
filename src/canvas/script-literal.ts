// A constant as a JavaScript literal that is safe inside an inline <script>: JSON, with the characters that could close the
// element or end a line escaped by a character map (JSON stays valid JavaScript, and \u003c means the same as <).
const ESCAPES: Record<string, string> = { "<": "\\u003c", ">": "\\u003e", "\u2028": "\\u2028", "\u2029": "\\u2029" };

export function scriptLiteral(value: unknown): string {
  return JSON.stringify(value).replace(/[<>\u2028\u2029]/g, ch => ESCAPES[ch]!);
}
