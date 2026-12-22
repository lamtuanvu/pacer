import { manifestSchema, type PluginManifest } from "@pacer/protocol-schema/plugin/protocol";
import raw from "../../crates/plugin-ops/bundled/pacer-classify.json";

/** Data lives in crates/plugin-ops/bundled (one source for the TS and Rust hosts). The host materializes configured net.http scopes from the same immutable adapter projection. */
export const manifest: PluginManifest = manifestSchema.parse(raw);
