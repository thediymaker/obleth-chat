// Shapes shared by the folder tools, the runner and the bridge.

export type FolderMode = "read" | "change";

/** One call as the server filed it: the tool's short name and its arguments. */
export interface FolderRequest {
  tool: string;
  arguments: Record<string, any>;
}

/** A folder connection as /api/connections lists it. */
export interface FolderConnection {
  id: string;
  name: string;
  mode: FolderMode;
  /** The folder's own name on disk, given when it was added. */
  folder: string;
}

/** What a call gives back: the model's text, and a short note for the step line. */
export interface Outcome {
  ok: boolean;
  output: string;
  note?: string;
}
