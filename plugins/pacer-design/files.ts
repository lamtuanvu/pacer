/** Embedded at compile time (`bun build --compile`); never read from disk at runtime. The skill bodies by bundle path, for `BundledPlugin.files`. */
import designSkill from "../../crates/design/assets/skill/design.md" with { type: "text" };

export const files: Record<string, string> = { "skill/design.md": designSkill };
