import { z } from "zod";
import type { MethodDef } from "./protocol";

/**
 * A directory tree the host granted to one call (`fs.tree`, protocol 1.13.0). Every limit keeps a legal request and
 * answer inside one 1 MiB line; anything larger is refused with an error.
 */
export const CALL_TREES_MAX = 8;
export const TREE_LIST_MAX = 500;
/** Entries the host reads from one directory before it refuses to list it. */
export const TREE_SCAN_MAX = 20_000;
/** The entries of one `list` page, serialized. */
export const TREE_LIST_MAX_BYTES = 512 * 1024;
export const TREE_READ_MAX_BYTES = 256 * 1024;
export const TREE_WRITE_MAX_BYTES = 512 * 1024;
/** A path inside a tree, in UTF-8 bytes, and its number of components. */
export const TREE_PATH_MAX_BYTES = 1024;
export const TREE_DEPTH_MAX = 32;

export type TreeMode = "read" | "read-write";

const base64Length = (bytes: number) => Math.ceil(bytes / 3) * 4;
const handle = z.string().min(1).max(64);
const path = z.string().max(TREE_PATH_MAX_BYTES);
const size = z.number().int().nonnegative().safe();
const method = (description: string, params: z.ZodTypeAny, result: z.ZodTypeAny): MethodDef => ({ description, params, result, deadlineMs: 5000 });

export const TREE_METHODS: Record<string, MethodDef> = {
  "capability.fs.tree.roots": method(
    "The directory trees the host granted to this call. Each `tree` handle works only for this call and stops working when it ends.",
    z.object({}).strict(),
    z.object({ trees: z.array(z.object({ tree: handle, name: z.string().max(64), path: z.string().max(4096), mode: z.enum(["read", "read-write"]) }).strict()).max(CALL_TREES_MAX) }).strict()),
  "capability.fs.tree.list": method(
    `List one directory of a granted tree in name order; an empty or absent path is its root. A page holds at most ${TREE_LIST_MAX} entries; pass \`next\` back as \`after\` for the following one. Links are listed but never followed. Version-control folders such as \`.git\` are never listed. \`skipped\` counts names that are not valid UTF-8. A directory of more than ${TREE_SCAN_MAX} entries is refused.`,
    z.object({ tree: handle, path: path.optional(), after: path.optional(), limit: z.number().int().positive().max(TREE_LIST_MAX).optional() }).strict(),
    z.object({ entries: z.array(z.object({ name: z.string().max(TREE_PATH_MAX_BYTES), kind: z.enum(["file", "directory", "symlink", "other"]) }).strict()).max(TREE_LIST_MAX),
      next: path.optional(), skipped: size }).strict()),
  "capability.fs.tree.read": method(
    "Read at most 256 KiB of a regular file in a granted tree. `size` and `mtimeMs` let the plugin notice a file that changed between two reads. Links, hard-linked files, special files and `.git` are refused.",
    z.object({ tree: handle, path, offset: size.optional(), length: z.number().int().nonnegative().max(TREE_READ_MAX_BYTES).optional() }).strict(),
    z.object({ base64: z.string().max(base64Length(TREE_READ_MAX_BYTES)), size, mtimeMs: z.number() }).strict()),
  "capability.fs.tree.write": method(
    "Replace or create a regular file of at most 512 KiB in a tree granted `read-write`, atomically, creating missing parent directories inside the tree. An existing file keeps its permissions; a file no one may write is refused.",
    z.object({ tree: handle, path, base64: z.string().max(base64Length(TREE_WRITE_MAX_BYTES)) }).strict(),
    z.object({ bytes: size }).strict()),
};
export const TREE_METHOD_CAPABILITY: Record<string, "fs.tree"> = Object.fromEntries(Object.keys(TREE_METHODS).map(name => [name, "fs.tree" as const]));
