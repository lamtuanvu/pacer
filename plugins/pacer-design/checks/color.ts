/** Colours as the checks read them: literal CSS colours and the computed values of a layout report. */
export type Rgba = [number, number, number, number];

/** The CSS named colours (all 148), as `name:rrggbb`. */
const NAMED = Object.fromEntries("aliceblue:f0f8ff antiquewhite:faebd7 aqua:00ffff aquamarine:7fffd4 azure:f0ffff beige:f5f5dc bisque:ffe4c4 black:000000 blanchedalmond:ffebcd blue:0000ff blueviolet:8a2be2 brown:a52a2a burlywood:deb887 cadetblue:5f9ea0 chartreuse:7fff00 chocolate:d2691e coral:ff7f50 cornflowerblue:6495ed cornsilk:fff8dc crimson:dc143c cyan:00ffff darkblue:00008b darkcyan:008b8b darkgoldenrod:b8860b darkgray:a9a9a9 darkgreen:006400 darkgrey:a9a9a9 darkkhaki:bdb76b darkmagenta:8b008b darkolivegreen:556b2f darkorange:ff8c00 darkorchid:9932cc darkred:8b0000 darksalmon:e9967a darkseagreen:8fbc8f darkslateblue:483d8b darkslategray:2f4f4f darkslategrey:2f4f4f darkturquoise:00ced1 darkviolet:9400d3 deeppink:ff1493 deepskyblue:00bfff dimgray:696969 dimgrey:696969 dodgerblue:1e90ff firebrick:b22222 floralwhite:fffaf0 forestgreen:228b22 fuchsia:ff00ff gainsboro:dcdcdc ghostwhite:f8f8ff gold:ffd700 goldenrod:daa520 gray:808080 green:008000 greenyellow:adff2f grey:808080 honeydew:f0fff0 hotpink:ff69b4 indianred:cd5c5c indigo:4b0082 ivory:fffff0 khaki:f0e68c lavender:e6e6fa lavenderblush:fff0f5 lawngreen:7cfc00 lemonchiffon:fffacd lightblue:add8e6 lightcoral:f08080 lightcyan:e0ffff lightgoldenrodyellow:fafad2 lightgray:d3d3d3 lightgreen:90ee90 lightgrey:d3d3d3 lightpink:ffb6c1 lightsalmon:ffa07a lightseagreen:20b2aa lightskyblue:87cefa lightslategray:778899 lightslategrey:778899 lightsteelblue:b0c4de lightyellow:ffffe0 lime:00ff00 limegreen:32cd32 linen:faf0e6 magenta:ff00ff maroon:800000 mediumaquamarine:66cdaa mediumblue:0000cd mediumorchid:ba55d3 mediumpurple:9370db mediumseagreen:3cb371 mediumslateblue:7b68ee mediumspringgreen:00fa9a mediumturquoise:48d1cc mediumvioletred:c71585 midnightblue:191970 mintcream:f5fffa mistyrose:ffe4e1 moccasin:ffe4b5 navajowhite:ffdead navy:000080 oldlace:fdf5e6 olive:808000 olivedrab:6b8e23 orange:ffa500 orangered:ff4500 orchid:da70d6 palegoldenrod:eee8aa palegreen:98fb98 paleturquoise:afeeee palevioletred:db7093 papayawhip:ffefd5 peachpuff:ffdab9 peru:cd853f pink:ffc0cb plum:dda0dd powderblue:b0e0e6 purple:800080 rebeccapurple:663399 red:ff0000 rosybrown:bc8f8f royalblue:4169e1 saddlebrown:8b4513 salmon:fa8072 sandybrown:f4a460 seagreen:2e8b57 seashell:fff5ee sienna:a0522d silver:c0c0c0 skyblue:87ceeb slateblue:6a5acd slategray:708090 slategrey:708090 snow:fffafa springgreen:00ff7f steelblue:4682b4 tan:d2b48c teal:008080 thistle:d8bfd8 tomato:ff6347 turquoise:40e0d0 violet:ee82ee wheat:f5deb3 white:ffffff whitesmoke:f5f5f5 yellow:ffff00 yellowgreen:9acd32".split(" ").map(p => p.split(":") as [string, string]).map(([n, h]) => [n, `#${h}`]));
export const NAMED_COLORS = new Set(Object.keys(NAMED));
/** Functions that write a colour; one of them that cannot be evaluated is reported, never skipped. */
export const COLOR_FUNCTIONS = new Set(["rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "oklch", "color", "color-mix", "light-dark"]);

const clamp = (n: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, n));
const encode = (v: number) => { const a = Math.abs(v); const e = a <= 0.0031308 ? 12.92 * a : 1.055 * a ** (1 / 2.4) - 0.055; return Math.round(clamp(Math.sign(v) * e, 0, 1) * 255); };
const decode = (v: number) => { const a = Math.abs(v); return Math.sign(v) * (a <= 0.04045 ? a / 12.92 : ((a + 0.055) / 1.055) ** 2.4); };
const mul = (m: number[][], v: number[]) => m.map(row => row[0]! * v[0]! + row[1]! * v[1]! + row[2]! * v[2]!);
const XYZ_TO_SRGB = [[3.2409699419045226, -1.537383177570094, -0.4986107602930034], [-0.9692436362808796, 1.8759675015077202, 0.04155505740717559], [0.05563007969699366, -0.20397695888897652, 1.0569715142428786]];
const D50_TO_D65 = [[0.9554734527042182, -0.023098536874261423, 0.0632593086610217], [-0.028369706963208136, 1.0099954580058226, 0.021041398966943008], [0.012314001688319899, -0.020507696433477912, 1.3303659366080753]];
const P3_TO_XYZ = [[0.4865709486482162, 0.26566769316909306, 0.1982172852343625], [0.2289745640697488, 0.6917385218365064, 0.079286914093745], [0, 0.04511338185890264, 1.043944368900976]];
const linearToRgb = (lin: number[]): [number, number, number] => [encode(lin[0]!), encode(lin[1]!), encode(lin[2]!)];

function hslToRgb(h: number, s: number, l: number): [number, number, number] {
  h = ((h % 360) + 360) % 360 / 360;
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s, p = 2 * l - q;
  const f = (t: number) => { t = (t + 1) % 1; return Math.round(255 * (t < 1 / 6 ? p + (q - p) * 6 * t : t < 1 / 2 ? q : t < 2 / 3 ? p + (q - p) * (2 / 3 - t) * 6 : p)); };
  return [f(h + 1 / 3), f(h), f(h - 1 / 3)];
}
function oklab(L: number, a: number, b: number): [number, number, number] {
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3, m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3, s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return linearToRgb([4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s, -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s, -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s]);
}
function lab(L: number, a: number, b: number): [number, number, number] {
  const e = 216 / 24389, k = 24389 / 27, fy = (L + 16) / 116, fx = fy + a / 500, fz = fy - b / 200;
  const x = fx ** 3 > e ? fx ** 3 : (116 * fx - 16) / k, y = L > k * e ? fy ** 3 : L / k, z = fz ** 3 > e ? fz ** 3 : (116 * fz - 16) / k;
  return linearToRgb(mul(XYZ_TO_SRGB, mul(D50_TO_D65, [x * 0.96422, y, z * 0.82521])));
}

/** One argument of a colour function: a number, a percentage (`pct` is what 100% means), an angle in degrees, or `none`. */
function arg(text: string, pct: number): number | null {
  if (text === "none") return 0;
  const m = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(%|deg|grad|rad|turn)?$/.exec(text);
  if (!m) return null;
  const n = parseFloat(m[1]!);
  switch (m[2]) { case "%": return n / 100 * pct; case "grad": return n * 0.9; case "rad": return n * 180 / Math.PI; case "turn": return n * 360; default: return n; }
}

/** A colour, or null when the text is not one this reads (`var()`, `currentcolor`, `color-mix()`, an unknown space). Only the first colour of the text is read. */
export function parseColor(text: string): Rgba | null {
  const s = text.trim().toLowerCase();
  if (s === "transparent") return [0, 0, 0, 0];
  if (Object.hasOwn(NAMED, s)) return parseColor(NAMED[s]!);
  const hex = /^#([0-9a-f]{3,8})$/.exec(s);
  if (hex) {
    let h = hex[1]!;
    if (h.length === 3 || h.length === 4) h = [...h].map(c => c + c).join("");
    if (h.length !== 6 && h.length !== 8) return null;
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1];
  }
  const fn = /^([a-z]+)\(([^()]{1,160})\)$/.exec(s);
  if (!fn) return null;
  const name = fn[1]!, parts = fn[2]!.split(/[\s,/]+/).filter(Boolean);
  let alphaText: string | undefined, space: string | undefined;
  if (name === "color") space = parts.shift();
  if (parts.length === 4) alphaText = parts.pop(); else if (parts.length !== 3) return null;
  const alpha = alphaText === undefined ? 1 : arg(alphaText, 1);
  if (alpha === null) return null;
  const a = clamp(alpha, 0, 1);
  const v = (i: number, pct: number) => arg(parts[i]!, pct);
  let rgb: [number, number, number] | null = null;
  if (name === "rgb" || name === "rgba") {
    const c = [v(0, 255), v(1, 255), v(2, 255)];
    if (c.some(x => x === null)) return null;
    rgb = c.map(x => clamp(Math.round(x!), 0, 255)) as [number, number, number];
  } else if (name === "hsl" || name === "hsla" || name === "hwb") {
    const h = v(0, 360), x = arg(parts[1]!, 1), y = arg(parts[2]!, 1);
    if (h === null || x === null || y === null) return null;
    if (name === "hwb") {
      const [r, g, b] = hslToRgb(h, 1, 0.5), w = clamp(x, 0, 1), k = clamp(y, 0, 1), f = w + k > 1 ? 1 / (w + k) : 1;
      rgb = [r, g, b].map(c => Math.round((c / 255 * (1 - w * f - k * f) + w * f) * 255)) as [number, number, number];
    } else rgb = hslToRgb(h, clamp(x > 1 ? x / 100 : x, 0, 1), clamp(y > 1 ? y / 100 : y, 0, 1));
  } else if (name === "oklab" || name === "oklch") {
    const L = v(0, 1), c1 = v(1, 0.4), c2 = name === "oklab" ? v(2, 0.4) : v(2, 360);
    if (L === null || c1 === null || c2 === null) return null;
    rgb = name === "oklab" ? oklab(L, c1, c2) : oklab(L, c1 * Math.cos(c2 * Math.PI / 180), c1 * Math.sin(c2 * Math.PI / 180));
  } else if (name === "lab" || name === "lch") {
    const L = v(0, 100), c1 = v(1, name === "lab" ? 125 : 150), c2 = name === "lab" ? v(2, 125) : v(2, 360);
    if (L === null || c1 === null || c2 === null) return null;
    rgb = name === "lab" ? lab(L, c1, c2) : lab(L, c1 * Math.cos(c2 * Math.PI / 180), c1 * Math.sin(c2 * Math.PI / 180));
  } else if (name === "color" && (space === "srgb" || space === "srgb-linear" || space === "display-p3")) {
    const c = [v(0, 1), v(1, 1), v(2, 1)];
    if (c.some(x => x === null)) return null;
    const n = c as number[];
    rgb = space === "srgb" ? n.map(x => Math.round(clamp(x, 0, 1) * 255)) as [number, number, number]
      : space === "srgb-linear" ? linearToRgb(n) : linearToRgb(mul(XYZ_TO_SRGB, mul(P3_TO_XYZ, n.map(decode))));
  }
  return rgb === null ? null : [rgb[0], rgb[1], rgb[2], a];
}

/** The first colour of a CSS value: a function with its (nested) parentheses, a hex colour or a word. */
export function leadingColor(value: string): string {
  const s = value.trim();
  const fn = /^[a-zA-Z-]+\(/.exec(s);
  if (fn) {
    let depth = 0;
    for (let i = fn[0].length - 1; i < Math.min(s.length, 400); i++) { if (s[i] === "(") depth++; else if (s[i] === ")" && --depth === 0) return s.slice(0, i + 1); }
    return s.slice(0, 400);
  }
  return /^#[0-9a-fA-F]+|^[a-zA-Z-]+/.exec(s)?.[0] ?? "";
}

/**
 * What the checks can say about a colour text: a colour they evaluate, one they cannot (a colour function they do not read),
 * or not a colour to judge (a keyword, `var()`, `currentcolor`).
 */
export function colorKind(text: string): "color" | "unverified" | "other" {
  if (parseColor(text) !== null) return "color";
  const fn = /^([a-z-]+)\(/i.exec(text.trim());
  return fn && COLOR_FUNCTIONS.has(fn[1]!.toLowerCase()) ? "unverified" : "other";
}

export const rgbKey = (c: Rgba) => `${c[0]},${c[1]},${c[2]}`;
export const hex = (c: Rgba) => `#${c.slice(0, 3).map(v => Math.round(v).toString(16).padStart(2, "0")).join("")}`;

/** `top` painted over `under`. */
export function over(top: Rgba, under: Rgba): Rgba {
  const a = top[3] + under[3] * (1 - top[3]);
  if (a <= 0) return [0, 0, 0, 0];
  const mix = (i: 0 | 1 | 2) => Math.round((top[i] * top[3] + under[i] * under[3] * (1 - top[3])) / a);
  return [mix(0), mix(1), mix(2), a];
}

const lin = (v: number) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; };
export const luminance = (c: Rgba) => 0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2]);
export function contrast(a: Rgba, b: Rgba): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}
