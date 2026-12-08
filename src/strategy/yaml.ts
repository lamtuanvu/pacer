/**
 * Block YAML for strategy drafts (`strategy.preview`, `strategy.save`).
 *
 * The layout is written here rather than taken from `Bun.YAML.stringify`, whose block layout
 * changed between Bun releases (1.4.4 writes `key: {}` and `key:` where 1.4.2 writes `key: ` and an
 * indented value on the next line). The native core (`stringify_yaml_bun` in crates/config/src/doc.rs)
 * writes this exact layout, so both cores emit identical bytes whatever Bun runs the TypeScript core.
 * Scalar quoting still comes from Bun: it is the same in both releases, and the native emitter mirrors it.
 */
type Collection = unknown[] | Record<string, unknown>;

const isCollection = (value: unknown): value is Collection => value !== null && typeof value === "object";
const scalar = (value: unknown) => Bun.YAML.stringify(value, null, 2);

function emit(value: unknown, indent: number): string {
  if (!isCollection(value)) return scalar(value);
  const entries = Array.isArray(value) ? [] : Object.entries(value);
  if (Array.isArray(value) ? value.length === 0 : entries.length === 0) return Array.isArray(value) ? "[]" : "{}";
  const nested = " ".repeat(indent + 2);
  const lines = Array.isArray(value)
    ? value.map(item => `- ${emit(item, indent + 2)}`)
    : entries.map(([key, item]) => isCollection(item)
      ? `${scalar(key)}: \n${nested}${emit(item, indent + 2)}`
      : `${scalar(key)}: ${emit(item, indent + 2)}`);
  return lines.join(`\n${" ".repeat(indent)}`);
}

/** Serialize a parsed strategy mapping as block YAML ending with one newline. */
export function stringifyStrategyYaml(value: unknown): string {
  return `${emit(value, 0)}\n`;
}
