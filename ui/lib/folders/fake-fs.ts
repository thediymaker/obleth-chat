// A folder in memory that answers as a browser's FileSystemDirectoryHandle does, for
// tests: the calls the folder tools make, the browser's DOMException names, a swap
// file while a writable is open, permissions, and failures on request.

export type Tree = { [name: string]: string | Uint8Array | Tree };

type FileNode = { kind: "file"; name: string; data: Uint8Array; lastModified: number };
type DirNode = { kind: "directory"; name: string; children: Map<string, Node> };
type Node = FileNode | DirNode;

export type FailOp = "getFile" | "close" | "removeEntry" | "move" | "createWritable" | "write" | "getFileHandle" | "getDirectoryHandle" | "entries";

export interface FakeOptions {
  /** Names match whatever their case, as on Windows and macOS disks. */
  caseInsensitive?: boolean;
  /** Other spellings the disk opens an entry under, as short names do: { "asked for": "entry" }. */
  alias?: Record<string, string>;
  permission?: { read: PermissionState; readwrite: PermissionState };
  /** What requestPermission answers; by default the current permission. */
  onRequest?: (mode: "read" | "readwrite") => PermissionState;
  /** File handles without move(), as in browsers that lack it. */
  noMove?: boolean;
  /** Throws a DOMException of that name when the operation reaches that path. */
  failOn?: { op: FailOp; path: string; name: string };
  /** Called as each operation starts, with the path it works on. */
  onOp?: (op: FailOp | "requestPermission" | "queryPermission", path: string) => void;
}

interface Shared {
  options: FakeOptions;
  permission: { read: PermissionState; readwrite: PermissionState };
  gone: boolean;
  clock: number;
  requests: ("read" | "readwrite")[];
}

const fail = (name: string, message = `A ${name} happened`) => new DOMException(message, name);
const encode = (text: string) => new TextEncoder().encode(text);
const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);

function build(name: string, tree: Tree, clock: () => number): DirNode {
  const children = new Map<string, Node>();
  for (const [key, value] of Object.entries(tree)) {
    // ArrayBuffer.isView, not instanceof: TextEncoder's arrays can come from another realm in tests.
    if (typeof value === "string" || ArrayBuffer.isView(value)) children.set(key, { kind: "file", name: key, data: typeof value === "string" ? encode(value) : new Uint8Array(value.buffer, value.byteOffset, value.byteLength), lastModified: clock() });
    else children.set(key, build(key, value, clock));
  }
  return { kind: "directory", name, children };
}

/** A File as getFile returns it: a snapshot of the bytes. */
class FakeFile {
  constructor(
    readonly name: string,
    private data: Uint8Array,
    readonly lastModified: number,
  ) {}
  get size() {
    return this.data.length;
  }
  get type() {
    return "";
  }
  slice(start = 0, end = this.data.length) {
    return new FakeFile(this.name, this.data.slice(start, end), this.lastModified);
  }
  async arrayBuffer() {
    return this.data.slice().buffer;
  }
  async bytes() {
    return this.data.slice();
  }
  async text() {
    return new TextDecoder().decode(this.data);
  }
}

abstract class FakeHandle {
  constructor(
    protected shared: Shared,
    readonly path: string,
  ) {}
  abstract readonly kind: "file" | "directory";
  abstract readonly name: string;
  protected abstract node(): Node;
  protected check(op: FailOp, path: string, mode: "read" | "readwrite" = "read") {
    this.shared.options.onOp?.(op, path);
    if (this.shared.gone) throw fail("NotFoundError");
    if (this.shared.permission[mode] !== "granted") throw fail("NotAllowedError");
    const f = this.shared.options.failOn;
    if (f && f.op === op && f.path === path) throw fail(f.name, `secret browser text about ${path}`);
  }
  async isSameEntry(other: FakeHandle) {
    return other.node() === this.node();
  }
  async queryPermission(descriptor?: { mode?: "read" | "readwrite" }) {
    this.shared.options.onOp?.("queryPermission", this.path);
    return this.shared.permission[descriptor?.mode ?? "read"];
  }
  async requestPermission(descriptor?: { mode?: "read" | "readwrite" }) {
    const mode = descriptor?.mode ?? "read";
    this.shared.options.onOp?.("requestPermission", this.path);
    this.shared.requests.push(mode);
    const answer = this.shared.options.onRequest ? this.shared.options.onRequest(mode) : this.shared.permission[mode];
    if (answer === "granted") {
      this.shared.permission[mode] = "granted";
      if (mode === "readwrite") this.shared.permission.read = "granted";
    }
    return answer;
  }
}

class FakeWritable {
  private chunks: Uint8Array[] = [];
  private done = false;
  constructor(
    private shared: Shared,
    private file: FakeFileHandle,
    private parent: DirNode,
    private swap: string,
  ) {}
  async write(data: string | BufferSource | { size: number }) {
    this.file.checkOp("write");
    if (this.done) throw fail("TypeError");
    if (typeof data === "string") this.chunks.push(encode(data));
    else if (data instanceof ArrayBuffer) this.chunks.push(new Uint8Array(data.slice(0)));
    else if (ArrayBuffer.isView(data)) this.chunks.push(new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength)));
    else throw fail("TypeError");
  }
  async close() {
    if (this.done) throw fail("TypeError");
    try {
      this.file.checkOp("close", "readwrite");
    } catch (error) {
      this.release();
      throw error;
    }
    const size = this.chunks.reduce((n, c) => n + c.length, 0);
    const data = new Uint8Array(size);
    let at = 0;
    for (const c of this.chunks) {
      data.set(c, at);
      at += c.length;
    }
    const node = this.file.fileNode();
    node.data = data;
    node.lastModified = ++this.shared.clock;
    this.release();
  }
  async abort() {
    this.release();
  }
  private release() {
    this.done = true;
    this.file.writing = false;
    this.parent.children.delete(this.swap);
  }
}

export class FakeFileHandle extends FakeHandle {
  readonly kind = "file" as const;
  writing = false;
  move?: (destination: FakeDirectory, name: string) => Promise<void>;
  constructor(
    shared: Shared,
    path: string,
    private file: FileNode,
    private parent: DirNode,
  ) {
    super(shared, path);
    if (!shared.options.noMove) this.move = (destination, name) => this.moveTo(destination, name);
  }
  get name() {
    return this.file.name;
  }
  protected node() {
    return this.file;
  }
  fileNode() {
    if (!this.parent.children.has(this.file.name)) throw fail("NotFoundError");
    return this.file;
  }
  checkOp(op: FailOp, mode: "read" | "readwrite" = "readwrite") {
    this.check(op, this.path, mode);
  }
  async getFile() {
    this.check("getFile", this.path);
    const node = this.fileNode();
    return new FakeFile(node.name, node.data, node.lastModified) as unknown as File;
  }
  async createWritable(options?: { keepExistingData?: boolean; mode?: string }) {
    this.check("createWritable", this.path, "readwrite");
    this.fileNode();
    if (this.writing && options?.mode === "exclusive") throw fail("NoModificationAllowedError");
    this.writing = true;
    const swap = `${this.file.name}.crswap`;
    this.parent.children.set(swap, { kind: "file", name: swap, data: new Uint8Array(), lastModified: this.shared.clock });
    const w = new FakeWritable(this.shared, this, this.parent, swap);
    if (options?.keepExistingData) await w.write(this.file.data as Uint8Array<ArrayBuffer>);
    return w as unknown as FileSystemWritableFileStream;
  }
  private async moveTo(destination: FakeDirectory, name: string) {
    this.check("move", this.path, "readwrite");
    const target = destination.dirNode();
    const existing = destination.find(name);
    if (existing && existing !== this.file) throw fail("InvalidModificationError");
    this.parent.children.delete(this.file.name);
    this.file.name = name;
    target.children.set(name, this.file);
    this.parent = target;
  }
}

export class FakeDirectory extends FakeHandle {
  readonly kind = "directory" as const;
  constructor(
    shared: Shared,
    path: string,
    private dir: DirNode,
  ) {
    super(shared, path);
  }
  get name() {
    return this.dir.name;
  }
  protected node() {
    return this.dir;
  }
  dirNode() {
    return this.dir;
  }
  /** The child of this name, by the disk's own rule for case. */
  find(name: string): Node | undefined {
    const exact = this.dir.children.get(name) ?? this.dir.children.get(this.shared.options.alias?.[name] ?? "");
    if (exact || !this.shared.options.caseInsensitive) return exact;
    for (const [key, node] of this.dir.children) if (key.toLowerCase() === name.toLowerCase()) return node;
    return undefined;
  }
  private child(node: Node): FakeHandle {
    return node.kind === "file" ? new FakeFileHandle(this.shared, join(this.path, node.name), node, this.dir) : new FakeDirectory(this.shared, join(this.path, node.name), node);
  }
  private validName(name: string) {
    if (!name || name === "." || name === ".." || name.includes("/")) throw new TypeError(`Name is not allowed.`);
  }
  async getFileHandle(name: string, options?: { create?: boolean }) {
    this.validName(name);
    this.check("getFileHandle", join(this.path, name), options?.create ? "readwrite" : "read");
    let node = this.find(name);
    if (!node) {
      if (!options?.create) throw fail("NotFoundError");
      node = { kind: "file", name, data: new Uint8Array(), lastModified: ++this.shared.clock };
      this.dir.children.set(name, node);
    }
    if (node.kind !== "file") throw fail("TypeMismatchError");
    return this.child(node) as unknown as FileSystemFileHandle;
  }
  async getDirectoryHandle(name: string, options?: { create?: boolean }) {
    this.validName(name);
    this.check("getDirectoryHandle", join(this.path, name), options?.create ? "readwrite" : "read");
    let node = this.find(name);
    if (!node) {
      if (!options?.create) throw fail("NotFoundError");
      node = { kind: "directory", name, children: new Map() };
      this.dir.children.set(name, node);
    }
    if (node.kind !== "directory") throw fail("TypeMismatchError");
    return this.child(node) as unknown as FileSystemDirectoryHandle;
  }
  async removeEntry(name: string, options?: { recursive?: boolean }) {
    this.check("removeEntry", join(this.path, name), "readwrite");
    const node = this.find(name);
    if (!node) throw fail("NotFoundError");
    if (node.kind === "directory" && node.children.size && !options?.recursive) throw fail("InvalidModificationError");
    this.dir.children.delete(node.name);
  }
  async *entries(): AsyncIterableIterator<[string, FileSystemHandle]> {
    this.check("entries", this.path);
    for (const node of [...this.dir.children.values()]) yield [node.name, this.child(node) as unknown as FileSystemHandle];
  }
  async *keys(): AsyncIterableIterator<string> {
    for await (const [name] of this.entries()) yield name;
  }
  async *values(): AsyncIterableIterator<FileSystemHandle> {
    for await (const [, handle] of this.entries()) yield handle;
  }
  [Symbol.asyncIterator]() {
    return this.entries();
  }
}

export interface FakeFolder extends FakeDirectory {
  /** The permission the browser holds now; tests change it to take access away. */
  permission: { read: PermissionState; readwrite: PermissionState };
  /** The modes requestPermission was asked for, in order. */
  requests: ("read" | "readwrite")[];
  /** The folder was moved or deleted on the computer. */
  vanish(): void;
  /** The same folder as a FileSystemDirectoryHandle. */
  handle: FileSystemDirectoryHandle;
}

/** A folder named name holding tree: strings are text files, Uint8Arrays files of those bytes, objects folders. */
export function fakeFolder(name: string, tree: Tree, options: FakeOptions = {}): FakeFolder {
  const shared: Shared = { options, permission: { read: "granted", readwrite: "granted", ...options.permission }, gone: false, clock: 1_700_000_000_000, requests: [] };
  const root = new FakeDirectory(shared, "", build(name, tree, () => ++shared.clock)) as FakeFolder;
  root.permission = shared.permission;
  root.requests = shared.requests;
  root.vanish = () => {
    shared.gone = true;
  };
  root.handle = root as unknown as FileSystemDirectoryHandle;
  return root;
}

function walk(f: FakeFolder, path: string): { parent: DirNode; node: Node | undefined; name: string } {
  const parts = path.split("/");
  let dir = f.dirNode();
  for (const part of parts.slice(0, -1)) {
    const next = dir.children.get(part);
    if (!next || next.kind !== "directory") throw new Error(`No folder ${part} in ${path}`);
    dir = next;
  }
  const name = parts[parts.length - 1];
  return { parent: dir, node: dir.children.get(name), name };
}

/** The text of a file, a byte order mark included, or undefined when there is none at path. */
export function read(f: FakeFolder, path: string): string | undefined {
  try {
    const { node } = walk(f, path);
    return node?.kind === "file" ? new TextDecoder("utf-8", { ignoreBOM: true }).decode(node.data) : undefined;
  } catch {
    return undefined;
  }
}

/** The names in a folder of the fake, sorted; undefined when there is no folder at path. */
export function names(f: FakeFolder, path = ""): string[] | undefined {
  const node = path ? walk(f, path).node : f.dirNode();
  return node?.kind === "directory" ? [...node.children.keys()].sort() : undefined;
}

/** Removes a file or folder behind the tools' back. */
export function remove(f: FakeFolder, path: string) {
  const { parent, name } = walk(f, path);
  parent.children.delete(name);
}

/** Changes a file behind the tools' back, as another program would: new text when given, and a new time. */
export function touch(f: FakeFolder, path: string, text?: string) {
  const { parent, node, name } = walk(f, path);
  if (node?.kind === "file") {
    if (text != null) node.data = encode(text);
    node.lastModified += 1000;
  } else if (!node) {
    parent.children.set(name, { kind: "file", name, data: encode(text ?? ""), lastModified: Date.now() });
  }
}
