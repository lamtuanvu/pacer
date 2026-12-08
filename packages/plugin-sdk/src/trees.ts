/** Directory trees the host granted to the current call (capability `fs.tree`, host >= 1.13.0). The host enforces every limit. */
type Call = <T = unknown>(method: string, params: unknown) => Promise<T>;

export interface Tree { tree: string; name: string; path: string; mode: "read" | "read-write" }
export interface TreeEntry { name: string; kind: "file" | "directory" | "symlink" | "other" }
export interface TreeListPage { entries: TreeEntry[]; next?: string; skipped: number }
export interface TreeChunk { base64: string; size: number; mtimeMs: number }

const CHUNK = 256 * 1024, WRITE_MAX = 512 * 1024, READ_MAX = 4 * 1024 * 1024;

export function createTrees(call: Call) {
  return {
    /** The trees of this call. A handle works only during this call. */
    async roots(): Promise<Tree[]> { return (await call<{ trees: Tree[] }>("capability.fs.tree.roots", {})).trees; },
    /** One page of a directory; pass `next` as `after` for the following page. */
    list(tree: string, path = "", after?: string): Promise<TreeListPage> {
      return call("capability.fs.tree.list", { tree, path, ...(after === undefined ? {} : { after }) });
    },
    /** A whole file, read in 256 KiB pieces; fails when the file changes meanwhile or is over `maxBytes` (4 MiB by default). */
    async read(tree: string, path: string, maxBytes = READ_MAX): Promise<Uint8Array> {
      const parts: Buffer[] = [];
      let offset = 0, first: TreeChunk | undefined;
      do {
        const chunk: TreeChunk = await call("capability.fs.tree.read", { tree, path, offset, length: CHUNK });
        first ??= chunk;
        if (chunk.size > maxBytes) throw new Error(`file is over ${maxBytes} bytes`);
        if (chunk.size !== first.size || chunk.mtimeMs !== first.mtimeMs) throw new Error("file changed during the read");
        const bytes = Buffer.from(chunk.base64, "base64");
        if (!bytes.length && offset < first.size) throw new Error("file changed during the read");
        parts.push(bytes);
        offset += bytes.length;
      } while (offset < first.size);
      return new Uint8Array(Buffer.concat(parts));
    },
    /** Replace or create a file of at most 512 KiB, atomically. */
    async write(tree: string, path: string, content: Uint8Array | string): Promise<void> {
      const bytes = Buffer.from(content as Uint8Array);
      if (bytes.length > WRITE_MAX) throw new Error("a tree write is at most 512 KiB");
      await call("capability.fs.tree.write", { tree, path, base64: bytes.toString("base64") });
    },
  };
}
