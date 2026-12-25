// GitHub connected once: the shapes api/src/code/github.rs and link.rs return, the
// queries over them, and the trips to GitHub (connect an account, make the app).

import { useQuery } from "@tanstack/react-query";
import { ApiError, api } from "@/lib/api";
import { count } from "@/lib/format";
import { useCapabilities } from "@/lib/queries";
import { useSession } from "@/lib/session";

/** GET /api/github */
export interface GithubView {
  /** Whether this server can keep GitHub connections at all. */
  available: boolean;
  app: { name: string; slug: string; url: string; installUrl: string; createsRepositories: boolean } | null;
  account: { login: string; name?: string | null; status: "connected" | "reconnect"; connectedAt?: string; url?: string } | null;
  /** Only for administrators: the addresses a hand-made app has to carry. */
  setup?: { homepage: string; callbackUrl: string; setupUrl: string };
  /** After Disconnect: whether GitHub took the revocation. */
  revoked?: boolean;
}

export interface GithubRepository {
  id: number;
  fullName: string;
  owner: string;
  name: string;
  private: boolean;
  defaultBranch: string;
  pushedAt?: string | null;
  canPush: boolean;
  url?: string | null;
  description?: string | null;
}

/** GET /api/github/repositories */
export interface GithubRepositories {
  login: string;
  repositories: GithubRepository[];
  /** The accounts the app was added to. */
  accounts: { id: number; login: string; organization: boolean; all: boolean; manageUrl?: string | null }[];
  more: boolean;
}

/** A project's link to a repository (the `link` of the code overview and of a chat's Git state). */
export interface CodeLink {
  repository: string;
  owner: string;
  name: string;
  branch: string;
  url: string;
  private: boolean;
  /** Whether the viewer's own Syncs go on to GitHub: each person chooses for themselves. */
  autoPush: boolean;
  toPush: number;
  toPull: number;
  remoteTip?: string | null;
  checkedAt?: string | null;
  pushedAt?: string | null;
  pulledAt?: string | null;
  pushError?: string | null;
  /** Whether the viewer owns the project, and so may change the link. */
  mine: boolean;
}

/** Where an administrator sets GitHub up for the server (Administration › System).
 *  The card is named in the query: a hash would be read as an old-style address
 *  (see lib/hash-links.ts) and sent to a page that does not exist. */
export const GITHUB_SETUP = "/settings/admin/system?show=github";

export const githubKey = ["github"] as const;
export const githubReposKey = ["github", "repositories"] as const;

export function useGithub() {
  const signedIn = useSession().phase === "ready";
  const on = !!useCapabilities().data?.features?.connections;
  return useQuery({
    queryKey: githubKey,
    queryFn: () => api.request<GithubView>("/api/github"),
    enabled: signedIn && on,
    staleTime: 30_000,
    retry: (failures, error) => !(error instanceof ApiError && error.code === "feature_off") && failures < 2,
  });
}

export function useGithubRepositories(enabled: boolean) {
  return useQuery({
    queryKey: githubReposKey,
    queryFn: () => api.request<GithubRepositories>("/api/github/repositories"),
    enabled,
    staleTime: 20_000,
    retry: false,
  });
}

/** Whether the person can act on GitHub now. */
export const githubReady = (view?: GithubView | null) => view?.account?.status === "connected";

/** Leaves for GitHub to connect the person's account; they come back to `next`. */
export async function connectGithub(next?: string) {
  const here = typeof window === "undefined" ? undefined : `${window.location.pathname}${window.location.search}`;
  const { url } = await api.request<{ url: string }>("/api/github/connect", { method: "POST", body: { next: next ?? here } });
  window.location.assign(url);
}

/**
 * Leaves for GitHub to make this server's app. GitHub takes the app's description as
 * a posted form, which Chat's own pages may not send elsewhere; the server answers a
 * page of its own that does.
 */
export async function createGithubApp(organization: string, createRepositories: boolean) {
  const { url } = await api.request<{ url: string }>("/api/github/app/manifest", {
    method: "POST",
    body: { ...(organization ? { organization } : {}), createRepositories },
  });
  window.location.assign(url);
}

/** What to say when a trip to GitHub ends, by the word the address carries. */
export function githubReturnMessage(outcome: string | null): string | null {
  switch (outcome) {
    case "connected":
      return "GitHub connected";
    case "app":
      return "The GitHub App is set up. People can connect their accounts now.";
    case "installed":
      return "Repository access updated";
    case "cancelled":
      return "GitHub was not connected: the request was cancelled there";
    case "expired":
      return "That trip to GitHub took too long or was started elsewhere. Try again.";
    case "failed":
      return "GitHub could not be connected. Try again.";
    default:
      return null;
  }
}

/** Whether an error asks the person to connect, or reconnect, GitHub. */
export const needsGithub = (e: unknown) => e instanceof ApiError && e.code === "github_connect";

/** The link's state in a few words: what waits on each side. */
export function linkSays(link: Pick<CodeLink, "toPush" | "toPull" | "checkedAt">) {
  if (!link.checkedAt) return "Not compared with GitHub yet";
  if (link.toPush && link.toPull) return `${count(link.toPush, "commit")} to push, ${link.toPull} to pull`;
  if (link.toPush) return `${count(link.toPush, "commit")} to push`;
  if (link.toPull) return `${count(link.toPull, "commit")} to pull`;
  return "Up to date";
}
