import type { HostClient } from "@pacer/plugin";
import type { SourceFiles } from "../system/source";

/** A failure the person or agent can act on; the handler turns it into the tool's error text. */
export class ToolError extends Error {}

type Trees = NonNullable<HostClient["trees"]>;

const decoder = new TextDecoder();
/** The tree names the host gives a project (`canvas-grant.ts`): ids have no `_` in a tree name. */
const treeSuffix = (projectId: string) => projectId.replace("_", "-");

/** One granted tree as a folder: text in, text out, every path below the tree. */
export interface Folder extends SourceFiles {
  write(path: string, text: string): Promise<void>;
  /** The file's bytes, as stored. */
  readBytes(path: string): Promise<Uint8Array | null>;
  /** `list`, for a folder that must exist to say it is empty. */
  exists(path: string): Promise<boolean>;
}

export function folder(trees: Trees, handle: string, writable: boolean): Folder {
  const missing = (error: unknown) => /not_found|ENOENT|no such|not found|not a directory/i.test(`${(error as { code?: string }).code ?? ""} ${(error as Error).message ?? ""}`);
  const list = async (dir: string) => {
    const out: { name: string; kind: "file" | "directory" | "symlink" | "other" }[] = [];
    let after: string | undefined;
    do {
      const page = await trees.list(handle, dir, after);
      out.push(...page.entries);
      after = page.next;
    } while (after !== undefined);
    return out;
  };
  return {
    async list(dir) { try { return await list(dir); } catch (error) { if (missing(error)) return []; throw error; } },
    async read(path) { try { return decoder.decode(await trees.read(handle, path)); } catch (error) { if (missing(error)) return null; throw error; } },
    async readBytes(path) { try { return await trees.read(handle, path); } catch (error) { if (missing(error)) return null; throw error; } },
    async exists(path) { try { await list(path); return true; } catch (error) { if (missing(error)) return false; throw error; } },
    async write(path, text) {
      if (!writable) throw new ToolError("this folder is read only");
      await trees.write(handle, path, text);
    },
  };
}

export interface ProjectAccess {
  project: Folder;
  source: Folder | null;
  /** The host path of the source folder, only to tell which folder a granted source is; never written anywhere. */
  sourceRoot: string | null;
}

/** The folders the host granted this call for `projectId`: the project (read and write) and its source (read only), if any. */
export async function projectAccess(host: HostClient, projectId: unknown): Promise<ProjectAccess> {
  if (typeof projectId !== "string" || !projectId) throw new ToolError("project is required: the id of a canvas project");
  if (!host.trees) throw new ToolError("the host granted no folders to this call");
  const roots = await host.trees.roots();
  const own = roots.find(root => root.name === `project-${treeSuffix(projectId)}`);
  if (!own) throw new ToolError(`project ${projectId} is not available to this call`);
  const source = roots.find(root => root.name === `source-${treeSuffix(projectId)}`);
  return { project: folder(host.trees, own.tree, true), source: source ? folder(host.trees, source.tree, false) : null, sourceRoot: source?.path ?? null };
}
