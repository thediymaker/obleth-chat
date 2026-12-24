// The Worker one folder call runs in (see runner.ts). The page posts the folder's
// handle and the call; at its commit point the call asks the page whether it may go
// on, and the answer comes back before anything on disk changes.

import type { FromWorker, ToWorker } from "./runner";
import { execute, PermissionLost } from "./tools";

const scope = self as unknown as {
  onmessage: ((event: MessageEvent<ToWorker>) => void) | null;
  postMessage(message: FromWorker): void;
};

let answer: ((go: boolean) => void) | null = null;

scope.onmessage = (event) => {
  const message = event.data;
  if (!message || typeof message !== "object") return;
  if (message.type === "commit") {
    answer?.(message.go === true);
    answer = null;
    return;
  }
  if (message.type !== "run") return;
  const commit = () =>
    new Promise<boolean>((resolve) => {
      answer = resolve;
      scope.postMessage({ type: "commit" });
    });
  execute(message.handle, message.request, { mode: message.mode, folder: message.folder, commit }).then(
    (outcome) => scope.postMessage({ type: "done", outcome }),
    (error) => {
      if (error instanceof PermissionLost) scope.postMessage({ type: "lost" });
      else scope.postMessage({ type: "done", outcome: { ok: false, output: "The browser could not do this (Error)." } });
    },
  );
};
