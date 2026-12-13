/** Strict XML plist subset parser, copied from the TypeScript service so scripts need no src/ import. */
const unxml = (s: string) => s.replaceAll("&lt;", "<").replaceAll("&gt;", ">").replaceAll("&quot;", '"').replaceAll("&apos;", "'").replaceAll("&amp;", "&");

export type PlistValue = string | number | boolean | PlistValue[] | { [key: string]: PlistValue };
/** Strict XML plist subset. Duplicate keys and unsupported values fail closed. */
export function parsePlistDictionary(text: string): { [key: string]: PlistValue } {
  if (text.length > 256 * 1024) throw new Error("plist exceeds inspection limit");
  let source = text.replace(/^\s*<\?xml[^?]*\?>/, "").replace(/<!--[^]*?-->/g, "");
  source = source.replace(/<!DOCTYPE plist PUBLIC "-\/\/Apple\/\/DTD PLIST 1\.0\/\/EN" "http:\/\/www\.apple\.com\/DTDs\/PropertyList-1\.0\.dtd">/, "").trim();
  const wrapper = source.match(/^<plist(?:\s+version="1\.0")?>([^]*)<\/plist>$/);
  if (!wrapper) throw new Error("unsupported plist document");
  source = wrapper[1];
  let at = 0;
  const space = () => { while (/\s/.test(source[at] ?? "") && at < source.length) at++; };
  const take = (token: string) => { space(); if (!source.startsWith(token, at)) return false; at += token.length; return true; };
  const content = (tag: string): string => {
    if (!take(`<${tag}>`)) throw new Error(`expected plist ${tag}`);
    const end = source.indexOf(`</${tag}>`, at);
    if (end < 0) throw new Error("unterminated plist value");
    const raw = source.slice(at, end); at = end + tag.length + 3;
    if (raw.includes("<") || /&(?!(?:amp|lt|gt|quot|apos);)/.test(raw)) throw new Error("unsupported plist text");
    return unxml(raw);
  };
  const value = (depth: number): PlistValue => {
    if (depth > 16) throw new Error("plist nesting exceeds inspection limit");
    space();
    if (take("<dict>")) {
      const result: { [key: string]: PlistValue } = Object.create(null);
      while (!take("</dict>")) {
        const key = content("key");
        if (Object.hasOwn(result, key)) throw new Error("duplicate plist key");
        result[key] = value(depth + 1);
      }
      return result;
    }
    if (take("<array>")) {
      const result: PlistValue[] = [];
      while (!take("</array>")) result.push(value(depth + 1));
      return result;
    }
    if (take("<true/>")) return true;
    if (take("<false/>")) return false;
    if (take("<string/>")) return "";
    if (source.startsWith("<string>", at)) return content("string");
    if (source.startsWith("<integer>", at)) {
      const raw = content("integer"), number = Number(raw);
      if (!/^-?\d+$/.test(raw) || !Number.isSafeInteger(number)) throw new Error("invalid plist integer");
      return number;
    }
    throw new Error("unsupported plist value");
  };
  const result = value(0); space();
  if (at !== source.length || !result || typeof result !== "object" || Array.isArray(result)) throw new Error("invalid plist dictionary");
  return result;
}
