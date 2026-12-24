// Runs one folder call off the page's main thread, in a Worker of its own that is
// ended when the call ends. A call is stopped after CALL_TIME_MS, unless it is a
// change that already passed its commit point: from there on the page waits for
// what really happened, so the model is never told a change was not made when it was.

import { execute, PermissionLost, READ_TOOLS } from "./tools";
import type { FolderMode, FolderRequest, Outcome } from "./types";

export const CALL_TIME_MS = 30_000;

export interface RunJob {
  handle: FileSystemDirectoryHandle;
  request: FolderRequest;
  mode: FolderMode;
  /** The connection's name. */
  folder: string;
}

export interface Runner {
  /** commit renews the call's claim; it is asked once, just before the first change to the disk. */
  run(job: RunJob, hooks: { commit: () => Promise<boolean> }): Promise<Outcome>;
}

/** Messages a folder Worker sends to the page. */
export type FromWorker = { type: "commit" } | { type: "done"; outcome: Outcome } | { type: "lost" };
/** Messages the page sends to a folder Worker. */
export type ToWorker = ({ type: "run" } & RunJob) | { type: "commit"; go: boolean };

const isRead = (tool: string) => (READ_TOOLS as readonly string[]).includes(tool);

function timedOut(job: RunJob): Outcome {
  return isRead(job.request.tool) ? { ok: false, output: "The browser stopped this call after 30 seconds. Narrow it with path or glob." } : { ok: false, output: "The browser stopped this call after 30 seconds; nothing was changed." };
}

function defaultWorker(): Worker | null {
  if (typeof Worker === "undefined") return null;
  try {
    return new Worker(new URL("./worker.ts", import.meta.url), { type: "module" });
  } catch {
    return null;
  }
}

export function createRunner(options: { makeWorker?: () => Worker | null; timeMs?: number } = {}): Runner {
  const makeWorker = options.makeWorker ?? defaultWorker;
  const timeMs = options.timeMs ?? CALL_TIME_MS;

  function inWorker(worker: Worker, job: RunJob, commit: () => Promise<boolean>): Promise<Outcome> {
    return new Promise((resolve, reject) => {
      let committed = false;
      let over = false;
      const finish = () => {
        over = true;
        clearTimeout(timer);
        worker.terminate();
      };
      const timer = setTimeout(() => {
        if (committed || over) return;
        finish();
        resolve(timedOut(job));
      }, timeMs);
      worker.onmessage = async (event: MessageEvent<FromWorker>) => {
        const message = event.data;
        if (over || !message || typeof message !== "object") return;
        if (message.type === "commit") {
          const go = await commit().catch(() => false);
          if (over) return;
          if (go) {
            committed = true;
            clearTimeout(timer);
          }
          worker.postMessage({ type: "commit", go } satisfies ToWorker);
        } else if (message.type === "done") {
          finish();
          resolve(message.outcome);
        } else if (message.type === "lost") {
          finish();
          reject(new PermissionLost());
        }
      };
      worker.onerror = () => {
        if (over) return;
        finish();
        resolve(committed ? { ok: false, output: "The browser stopped part way through this change, so it is not known whether it was made. Read the file to check." } : { ok: false, output: "The browser could not do this (WorkerError)." });
      };
      worker.postMessage({ type: "run", ...job } satisfies ToWorker);
    });
  }

  /** Without Worker support the call runs on the page, under the same time limit and commit rule. */
  function inPage(job: RunJob, commit: () => Promise<boolean>): Promise<Outcome> {
    let state = "running" as "running" | "committed" | "stopped";
    const stopped = () => state === "stopped";
    const guarded = async () => {
      if (stopped()) return false;
      const go = await commit().catch(() => false);
      if (stopped()) return false;
      if (go) state = "committed";
      return go;
    };
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (state === "committed") return;
        state = "stopped";
        resolve(timedOut(job));
      }, timeMs);
      execute(job.handle, job.request, { mode: job.mode, folder: job.folder, commit: guarded }).then(
        (outcome) => {
          clearTimeout(timer);
          if (state !== "stopped") resolve(outcome);
        },
        (error) => {
          clearTimeout(timer);
          if (state !== "stopped") reject(error);
        },
      );
    });
  }

  return {
    run(job, { commit }) {
      const worker = makeWorker();
      return worker ? inWorker(worker, job, commit) : inPage(job, commit);
    },
  };
}
