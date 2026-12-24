// A project's files as a tree of folders, from the flat list of paths the server
// gives. Folders come before files, each in name order; a folder that holds only
// one folder is shown joined with it ("src/lib"), as editors do.

export interface TreeFile {
  path: string;
  size?: number;
}

export interface TreeNode {
  /** What the row shows: a file's name, or a folder's (joined) name. */
  name: string;
  /** The full path: of the file, or of the folder without a trailing slash. */
  path: string;
  file?: TreeFile;
  children?: TreeNode[];
  /** How many files a folder holds, at any depth. */
  files?: number;
}

export function fileTree(files: TreeFile[]): TreeNode[] {
  const root: TreeNode = { name: "", path: "", children: [] };
  const folders = new Map<string, TreeNode>();
  for (const file of files) {
    const parts = file.path.split("/");
    let at = root;
    parts.forEach((part, i) => {
      const path = parts.slice(0, i + 1).join("/");
      if (i === parts.length - 1) {
        at.children!.push({ name: part, path, file });
        return;
      }
      let next = folders.get(path);
      if (!next) {
        next = { name: part, path, children: [] };
        folders.set(path, next);
        at.children!.push(next);
      }
      at = next;
    });
  }
  const tidy = (node: TreeNode): TreeNode => {
    if (!node.children) return node;
    let children = node.children.map(tidy);
    let { name } = node;
    let { path } = node;
    // Join a chain of folders that hold nothing else.
    while (node !== root && children.length === 1 && children[0]!.children) {
      const only = children[0]!;
      name = `${name}/${only.name}`;
      path = only.path;
      children = only.children!;
    }
    children.sort((a, b) => Number(!!b.children) - Number(!!a.children) || a.name.localeCompare(b.name));
    const files = children.reduce((n, child) => n + (child.children ? (child.files ?? 0) : 1), 0);
    return { name, path, children, files };
  };
  return tidy(root).children ?? [];
}

/** The folders to open so that `path` shows. */
export function foldersOf(tree: TreeNode[], path: string): string[] {
  const open: string[] = [];
  const walk = (nodes: TreeNode[]) => {
    for (const node of nodes) {
      if (node.children && (path === node.path || path.startsWith(`${node.path}/`))) {
        open.push(node.path);
        walk(node.children);
      }
    }
  };
  walk(tree);
  return open;
}
