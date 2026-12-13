import { closeSync, constants, existsSync, fstatSync, lstatSync, linkSync, openSync, readdirSync, readSync, unlinkSync, writeSync, fsyncSync, type Stats } from "node:fs";
import { basename, dirname, join } from "node:path";
import { gunzipSync, gzipSync } from "node:zlib";

// Archive limits and signing context. These mirror the verifier in the TypeScript plugin host
// (and its Rust successor); test/plugins-archive.test.ts packs with this script and verifies with that host.
const MAX_ARCHIVE_BYTES = 50 * 1024 * 1024;
const MAX_FILE_BYTES = 200 * 1024 * 1024;
const MAX_ENTRIES = 10_000;
const ARCHIVE_SIGNATURE_CONTEXT = "pacer-plugin-archive/v1\0";
function archiveSignedMessage(archive: Uint8Array): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(Buffer.concat([Buffer.from(ARCHIVE_SIGNATURE_CONTEXT, "ascii"), archive]));
}

const BLOCK = 512;
type Input = { path: string; directory: boolean; bytes: Buffer };

function octal(header: Buffer, offset: number, width: number, value: number): void {
  const text = value.toString(8);
  if (text.length >= width) throw new Error("tar header number too large");
  header.write(text.padStart(width - 1, "0") + "\0", offset, width, "ascii");
}
function header(entry: Input, entryPoint: string | null): Buffer {
  const block = Buffer.alloc(BLOCK);
  const name = entry.path + (entry.directory ? "/" : "");
  if (Buffer.byteLength(name) > 100) throw new Error("plugin archive path exceeds ustar name limit");
  block.write(name, 0, 100, "utf8");
  octal(block, 100, 8, entry.directory || entry.path === entryPoint ? 0o700 : 0o600);
  octal(block, 108, 8, 0); octal(block, 116, 8, 0);
  octal(block, 124, 12, entry.bytes.length); octal(block, 136, 12, 0);
  block.fill(32, 148, 156);
  block.write(entry.directory ? "5" : "0", 156, 1, "ascii");
  block.write("ustar\0", 257, 6, "ascii"); block.write("00", 263, 2, "ascii");
  octal(block, 148, 8, block.reduce((sum, byte) => sum + byte, 0));
  return block;
}
/** Structural check of the emitted archive: header checksums, one id root, no data on directories, manifest present, zero padding, trailer. */
function selfCheck(archive: Uint8Array): void {
  const tar = gunzipSync(Buffer.from(archive), { maxOutputLength: MAX_FILE_BYTES + MAX_ENTRIES * 2 * BLOCK + 1024 });
  let cursor = 0, root: string | null = null, manifest = false, count = 0, ended = false;
  while (cursor + BLOCK <= tar.length) {
    const head = tar.subarray(cursor, cursor + BLOCK);
    if (head.every(byte => byte === 0)) { ended = tar.subarray(cursor).every(byte => byte === 0); break; }
    if (++count > MAX_ENTRIES) throw new Error("plugin archive entry count exceeds 10000");
    const sum = head.reduce((total, byte, i) => total + (i >= 148 && i < 156 ? 32 : byte), 0);
    if (Number.parseInt(head.toString("ascii", 148, 155), 8) !== sum) throw new Error("tar checksum mismatch");
    const raw = head.toString("utf8", 0, 100).replace(/\0.*$/s, "");
    const directory = head[156] === 0x35;
    const name = directory ? raw.replace(/\/$/, "") : raw;
    const size = Number.parseInt(head.toString("ascii", 124, 135), 8);
    if (!name || name.startsWith("/") || name.split("/").some(part => part === ".." || part === "." || part === "")) throw new Error("invalid archive path");
    if (root === null) {
      if (!directory) throw new Error("archive must begin with one id root directory");
      root = name;
    } else if (name !== root && !name.startsWith(root + "/")) throw new Error("second root or root shadowing refused");
    if (directory && size !== 0) throw new Error("directory has data");
    const padded = Math.ceil(size / BLOCK) * BLOCK;
    if (cursor + BLOCK + padded > tar.length) throw new Error("truncated tar entry");
    if (tar.subarray(cursor + BLOCK + size, cursor + BLOCK + padded).some(byte => byte !== 0)) throw new Error("nonzero tar padding");
    if (name === `${root}/pacer-plugin.json`) manifest = true;
    cursor += BLOCK + padded;
  }
  if (!ended) throw new Error("truncated tar trailer");
  if (!manifest) throw new Error("missing manifest");
}
function inventory(folder: string): Input[] {
  const root = basename(folder);
  if (!/^[a-z0-9-]{2,64}$/.test(root) || !lstatSync(folder).isDirectory() || lstatSync(folder).isSymbolicLink()) throw new Error("invalid plugin folder");
  const entries: Input[] = [{ path: root, directory: true, bytes: Buffer.alloc(0) }];
  let expanded = 0;
  function walk(directory: string, relative: string): void {
    for (const name of readdirSync(directory).sort()) {
      if (!name || name === "." || name === ".." || name.includes("/") || name.includes("\\")) throw new Error("invalid plugin path");
      const path = join(directory, name), stat = lstatSync(path), archivePath = `${root}/${relative ? relative + "/" : ""}${name}`;
      if (stat.isSymbolicLink()) throw new Error("plugin input symlink refused");
      if (stat.isDirectory()) {
        entries.push({ path: archivePath, directory: true, bytes: Buffer.alloc(0) });
        walk(path, relative ? `${relative}/${name}` : name);
      } else if (stat.isFile() && stat.nlink === 1) {
        const bytes = readPluginInput(path, stat, MAX_FILE_BYTES - expanded);
        expanded += bytes.length;
        if (expanded > MAX_FILE_BYTES) throw new Error("plugin expanded bytes exceed 200 MB");
        entries.push({ path: archivePath, directory: false, bytes });
      } else throw new Error("unsupported plugin input type or hardlink");
      if (entries.length > MAX_ENTRIES) throw new Error("plugin archive entry count exceeds 10000");
    }
  }
  walk(folder, "");
  return entries;
}
/** Bind the opened regular file to the exact pathname identity observed by inventory. */
export function readPluginInput(path: string, inspected: Stats, remaining: number, afterLstat?: () => void): Buffer {
  afterLstat?.();
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const opened = fstatSync(fd);
    if (!opened.isFile() || opened.dev !== inspected.dev || opened.ino !== inspected.ino || opened.nlink !== 1) {
      throw new Error("plugin input identity changed");
    }
    return readBoundedPluginFile(fd, remaining);
  } finally { closeSync(fd); }
}
/** Read only the checked size; the optional hook makes the growth race deterministic in tests. */
export function readBoundedPluginFile(fd: number, remaining: number, afterSizeChecked?: () => void): Buffer {
  const before = fstatSync(fd);
  if (!before.isFile() || before.nlink !== 1 || before.size > remaining) throw new Error("plugin input changed or exceeds 200 MB");
  afterSizeChecked?.();
  const bytes = Buffer.alloc(before.size);
  let offset = 0;
  while (offset < bytes.length) {
    const count = readSync(fd, bytes, offset, bytes.length - offset, null);
    if (count === 0) throw new Error("plugin input changed during bounded read");
    offset += count;
  }
  const extra = Buffer.alloc(1);
  const grew = readSync(fd, extra, 0, 1, null) !== 0;
  const after = fstatSync(fd);
  if (grew || after.dev !== before.dev || after.ino !== before.ino || after.size !== before.size || after.nlink !== 1 ||
      after.mtimeMs !== before.mtimeMs || after.ctimeMs !== before.ctimeMs) {
    throw new Error("plugin input changed during bounded read");
  }
  return bytes;
}
function privateKeyBytes(path: string): Buffer {
  const stat = lstatSync(path);
  if (!stat.isFile() || stat.isSymbolicLink() || stat.nlink !== 1 || (stat.mode & 0o777) !== 0o600 || (process.getuid && stat.uid !== process.getuid())) throw new Error("private key must be an owned 0600 regular file");
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const current = fstatSync(fd);
    if (!current.isFile() || current.dev !== stat.dev || current.ino !== stat.ino || current.nlink !== 1 || (current.mode & 0o777) !== 0o600) throw new Error("private key identity changed");
    if (current.size > 16 * 1024) throw new Error("private key file too large");
    const pem = readBoundedPluginFile(fd, 16 * 1024).toString("utf8");
    const after = fstatSync(fd);
    if ((after.mode & 0o777) !== 0o600 || (process.getuid && after.uid !== process.getuid())) throw new Error("private key identity changed");
    const match = /^-----BEGIN PRIVATE KEY-----\r?\n([A-Za-z0-9+/=\r\n]+)-----END PRIVATE KEY-----\r?\n?$/.exec(pem);
    if (!match) throw new Error("private key PEM invalid");
    return Buffer.from(match[1]!.replace(/\s/g, ""), "base64");
  } finally { closeSync(fd); }
}
export function publishAbsent(path: string, bytes: Buffer, beforeLink?: () => void): { dev: number; ino: number } {
  const temp = join(dirname(path), `.${basename(path)}.${crypto.randomUUID()}.tmp`);
  let fd: number | undefined;
  let identity: { dev: number; ino: number } | undefined;
  let linked = false;
  try {
    fd = openSync(temp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o600);
    let written = 0;
    while (written < bytes.length) written += writeSync(fd, bytes, written);
    fsyncSync(fd);
    const stat = fstatSync(fd);
    identity = { dev: stat.dev, ino: stat.ino };
    closeSync(fd);
    fd = undefined;
    beforeLink?.();
    linkSync(temp, path);
    linked = true;
    const directory = openSync(dirname(path), constants.O_RDONLY | constants.O_DIRECTORY);
    try { fsyncSync(directory); }
    finally { closeSync(directory); }
    return identity;
  } catch (error) {
    if (linked && identity) {
      const current = lstatSync(path);
      if (current.dev === identity.dev && current.ino === identity.ino) unlinkSync(path);
    }
    throw error;
  } finally {
    if (fd !== undefined) closeSync(fd);
    try { unlinkSync(temp); }
    catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
  }
}
export async function packPlugin(folder: string, privateKeyFile: string, archiveFile: string): Promise<void> {
  if (existsSync(archiveFile) || existsSync(`${archiveFile}.sig`)) throw new Error("archive output already exists");
  const entries = inventory(folder);
  const manifestInput = entries.find(entry => entry.path === `${basename(folder)}/pacer-plugin.json` && !entry.directory);
  if (!manifestInput) throw new Error("missing plugin manifest");
  let manifest: { entry?: string };
  try { manifest = JSON.parse(manifestInput.bytes.toString("utf8")); }
  catch { throw new Error("invalid plugin manifest"); }
  const blocks: Buffer[] = [];
  for (const entry of entries) {
    blocks.push(header(entry, manifest.entry ? `${basename(folder)}/${manifest.entry}` : null));
    if (!entry.directory) blocks.push(entry.bytes, Buffer.alloc((BLOCK - entry.bytes.length % BLOCK) % BLOCK));
  }
  blocks.push(Buffer.alloc(1024));
  const archive = gzipSync(Buffer.concat(blocks));
  if (archive.length > MAX_ARCHIVE_BYTES) throw new Error("archive exceeds 50 MB compressed limit");
  selfCheck(archive); // The packer must emit only the verifier's grammar.
  const keyBytes = privateKeyBytes(privateKeyFile);
  let key: CryptoKey;
  try { key = await crypto.subtle.importKey("pkcs8", Uint8Array.from(keyBytes), "Ed25519", false, ["sign"]); }
  finally { keyBytes.fill(0); }
  const signature = Buffer.from(await crypto.subtle.sign("Ed25519", key, archiveSignedMessage(archive))).toString("base64");
  const published = publishAbsent(archiveFile, archive);
  // The `.sig` file is exactly the canonical base64 signature, with no trailing newline, as the verifier requires.
  try { publishAbsent(`${archiveFile}.sig`, Buffer.from(signature)); }
  catch (error) {
    const current = lstatSync(archiveFile);
    if (current.dev === published.dev && current.ino === published.ino) unlinkSync(archiveFile);
    throw error;
  }
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const values = new Map<string, string>();
  for (let i = 0; i < args.length; i += 2) {
    if (!["--plugin-dir", "--key", "--out"].includes(args[i] ?? "") || !args[i + 1] || values.has(args[i]!)) {
      throw new Error("usage: bun scripts/plugin-pack.ts --plugin-dir DIR --key PRIVATE_KEY_FILE --out ARCHIVE.tgz");
    }
    values.set(args[i]!, args[i + 1]!);
  }
  if (values.size !== 3) throw new Error("usage: bun scripts/plugin-pack.ts --plugin-dir DIR --key PRIVATE_KEY_FILE --out ARCHIVE.tgz");
  await packPlugin(values.get("--plugin-dir")!, values.get("--key")!, values.get("--out")!);
}
