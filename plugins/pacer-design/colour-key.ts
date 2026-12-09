import { hex, parseColor } from "./checks/color";

/**
 * One value for a colour, for the acceptance points and for their comparison: 8-bit sRGB as `#rrggbb`, with an 8-bit alpha
 * (`#rrggbbaa`) below 1, and `transparent` for every colour with no alpha. A text that is not a colour this reads is kept as it is.
 */
export function colourKey(text: string): string {
  const c = parseColor(text);
  if (!c) return text.trim().toLowerCase().replace(/\s+/g, " ");
  const alpha = Math.round(Math.min(1, Math.max(0, c[3])) * 255);
  if (alpha === 0) return "transparent";
  return alpha === 255 ? hex(c) : `${hex(c)}${alpha.toString(16).padStart(2, "0")}`;
}
