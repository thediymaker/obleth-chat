// Where this browser keeps the folders a person opened, so a later visit can ask the
// browser for them again without the picker. Each record belongs to one signed-in
// person and one folder connection; nothing here ever goes to the server.

export interface StoredFolder {
  /** `${userId}:${connectionId}` */
  key: string;
  userId: string;
  connectionId: string;
  handle: FileSystemDirectoryHandle;
  /** The folder's name on disk. */
  name: string;
  savedAt: number;
}

export interface HandleStore {
  list(): Promise<StoredFolder[]>;
  put(record: StoredFolder): Promise<void>;
  remove(key: string): Promise<void>;
  clear(): Promise<void>;
}

const DATABASE = "obleth-chat-folders";
const STORE = "handles";

function done<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

/** The records in IndexedDB; a browser without it keeps nothing between visits. */
export function indexedDbStore(): HandleStore {
  let opening: Promise<IDBDatabase | null> | null = null;
  const database = () =>
    (opening ??= new Promise<IDBDatabase | null>((resolve) => {
      if (typeof indexedDB === "undefined") return resolve(null);
      const request = indexedDB.open(DATABASE, 1);
      request.onupgradeneeded = () => {
        if (!request.result.objectStoreNames.contains(STORE)) request.result.createObjectStore(STORE, { keyPath: "key" });
      };
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => resolve(null);
      request.onblocked = () => resolve(null);
    }));
  const objects = async (mode: IDBTransactionMode) => (await database())?.transaction(STORE, mode).objectStore(STORE) ?? null;
  return {
    async list() {
      const store = await objects("readonly");
      return store ? ((await done(store.getAll())) as StoredFolder[]) : [];
    },
    async put(record) {
      const store = await objects("readwrite");
      if (store) await done(store.put(record));
    },
    async remove(key) {
      const store = await objects("readwrite");
      if (store) await done(store.delete(key));
    },
    async clear() {
      const store = await objects("readwrite");
      if (store) await done(store.clear());
    },
  };
}

/** Records in memory, for tests and pages that keep nothing. */
export function memoryStore(initial: StoredFolder[] = []): HandleStore & { records: Map<string, StoredFolder> } {
  const records = new Map(initial.map((r) => [r.key, r]));
  return {
    records,
    list: async () => [...records.values()],
    async put(record) {
      records.set(record.key, record);
    },
    async remove(key) {
      records.delete(key);
    },
    async clear() {
      records.clear();
    },
  };
}
