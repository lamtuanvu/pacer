// Text that agents wrote (project names, what a board says about itself), made safe to quote in one line.

/** C0/C1 controls, zero-width and bidirectional formatting, line and paragraph separators. */
const CONTROL = /[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]+/g;

/** Untrusted text as one bounded line. The Rust twin is `plain_line` in crates/read-model/src/attention.rs. */
export const line = (s: string, max: number): string => Array.from(s.replace(CONTROL, " ").trim()).slice(0, max).join("");
