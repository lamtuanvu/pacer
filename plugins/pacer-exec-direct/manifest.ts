import { manifestSchema, type PluginManifest } from "@pacer/protocol-schema/plugin/protocol";
import raw from "../../crates/plugin-ops/bundled/pacer-exec-direct.json";

/** Data lives in crates/plugin-ops/bundled (one source for the TS and Rust hosts). */
export const manifest: PluginManifest = manifestSchema.parse(raw);
