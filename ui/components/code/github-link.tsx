"use client";

// A project's link to a GitHub repository, on its Code tab: what waits to be pushed
// and pulled, the two buttons, whether the viewer's own Syncs go on to GitHub, and for
// the owner the link itself (make it, remove it). The dialog picks a repository the person's connection can
// reach, or makes a new one. Nobody types a token here.

import { useQueryClient } from "@tanstack/react-query";
import { ArrowDownToLine, ArrowRight, ArrowUpFromLine, ExternalLink, FolderGit2, GitPullRequest, Globe, Lock, RefreshCw, Search, TriangleAlert } from "lucide-react";
import Link from "next/link";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Eyebrow } from "@/components/app-shell/page";
import { Dropdown, FormActions, FormDialog, FormError, Note, Pill, SwitchField, TextField, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { ApiError, api } from "@/lib/api";
import { GITHUB_SETUP, type CodeLink, type GithubRepository, type GithubView, connectGithub, githubReady, linkSays, needsGithub, useGithub, useGithubRepositories } from "@/lib/code/github";
import { type CodeOverview, projectCodePath, slug } from "@/lib/code/model";
import { ago, count } from "@/lib/format";
import { useSession } from "@/lib/session";
import { cn } from "@/lib/utils";
import { codeKeys } from "./export-dialog";

const card = "rounded-lg border bg-card p-4";
/** GitHub is looked at again when the Code tab opens and the last look is this old. */
const STALE_MS = 2 * 60_000;

type LinkAnswer = { link: CodeLink | null };

/** The connect prompt, for someone who has not connected GitHub (or has to again). */
export function ConnectPrompt({ view, again }: { view: GithubView; again?: boolean }) {
  const [busy, setBusy] = useState(false);
  const { isAdmin } = useSession();
  if (!view.app)
    return (
      <Note>
        GitHub is not set up on this server yet.{" "}
        {isAdmin ? (
          <Link href={GITHUB_SETUP} className="underline underline-offset-2">
            Set it up once in Administration › System
          </Link>
        ) : (
          "An administrator sets it up once"
        )}
        ; after that everyone connects their own GitHub account here.
      </Note>
    );
  return (
    <div className="grid gap-2">
      <Note>{again ? "Your GitHub connection has ended. Connect again to push and pull." : "Connect your GitHub account once to push and pull. No token to paste."}</Note>
      <div>
        <Button
          size="sm"
          disabled={busy}
          onClick={async () => {
            setBusy(true);
            try {
              await connectGithub();
            } catch (e) {
              toast((e as Error).message);
              setBusy(false);
            }
          }}
        >
          {again ? "Connect again" : "Connect GitHub"} <ArrowRight />
        </Button>
      </div>
    </div>
  );
}

/** The GitHub card of the Code tab's overview. */
export function GithubCard({ projectId, name, overview, mine, plain }: { projectId: string; name: string; overview: CodeOverview; mine: boolean; /** Inside a dialog that has the frame and the heading already. */ plain?: boolean }) {
  const queries = useQueryClient();
  const { data: view } = useGithub();
  const confirm = useConfirm();
  const [busy, setBusy] = useState("");
  const [linking, setLinking] = useState(false);
  const [offer, setOffer] = useState<{ message: string; pull?: string } | null>(null);
  const [lost, setLost] = useState(false);
  const link = overview.link ?? null;
  const ready = githubReady(view) && !lost;
  const base = projectCodePath(projectId);
  const refresh = () => queries.invalidateQueries({ queryKey: codeKeys.all(projectId) });

  // A quiet look at GitHub when the tab opens and the last one is old.
  const looked = useRef(false);
  const stale = !link?.checkedAt || Date.now() - new Date(link.checkedAt).getTime() > STALE_MS;
  useEffect(() => {
    if (!link || !ready || !stale || looked.current) return;
    looked.current = true;
    api
      .request<LinkAnswer>(`${base}/link/check`, { method: "POST" })
      .then(refresh)
      .catch((e) => needsGithub(e) && setLost(true));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once per visit
  }, [!!link, ready, stale]);

  if (!view?.available) return null;

  // `agreed` goes with a request that sends code to GitHub, once the person has said
  // that a public repository may have it.
  async function run<T>(what: string, request: (agreed: string) => Promise<T>, done: (answer: T) => void, agreed = "") {
    if (busy) return;
    setBusy(what);
    setOffer(null);
    try {
      done(await request(agreed));
    } catch (e) {
      if (needsGithub(e)) setLost(true);
      else if (e instanceof ApiError && e.code === "github_public")
        confirm.ask({
          title: "Push to a public repository?",
          text: `${e.message}.${link?.toPush ? ` ${count(link.toPush, "commit")} would go there now.` : ""} You are asked this once.`,
          label: what === "auto" ? "Push after your Syncs" : "Push",
          cancel: "Not now",
          action: () => run(what, request, done, "?public=true"),
        });
      else if (e instanceof ApiError && (e.code === "github_protected" || e.code === "github_conflict")) setOffer({ message: e.message });
      else toast((e as Error).message);
    } finally {
      await refresh();
      setBusy("");
    }
  }
  const push = () =>
    run(
      "push",
      (agreed) => api.request<{ pushed: number; notice?: string }>(`${base}/push${agreed}`, { method: "POST" }),
      (r) => toast(r.notice ? r.notice : r.pushed ? `Pushed ${count(r.pushed, "commit")} to GitHub` : "GitHub already has everything"),
    );
  const pull = () =>
    run(
      "pull",
      () => api.request<{ pulled: number; merged?: boolean }>(`${base}/pull`, { method: "POST" }),
      (r) => toast(!r.pulled ? "Nothing new on GitHub" : r.merged ? `Pulled ${count(r.pulled, "commit")} and combined them with the project’s. Chats get them with their next Sync.` : `Pulled ${count(r.pulled, "commit")}. Chats get them with their next Sync.`),
    );
  const check = () => run("check", () => api.request<LinkAnswer>(`${base}/link/check`, { method: "POST" }), () => undefined);
  const openPull = () =>
    run(
      "pr",
      (agreed) => api.request<{ url: string; branch: string; existing: boolean; left?: string | null }>(`${base}/pull-request${agreed}`, { method: "POST" }),
      (r) => {
        const said = r.existing ? `The pull request from ${r.branch} now has the project’s latest code.` : `The project’s code is on the branch ${r.branch}, with a pull request open.`;
        setOffer({ message: r.left ? `${said} ${r.left} has commits this project does not have, so it stays as it is.` : said, pull: r.url });
      },
    );
  const setAuto = (on: boolean) =>
    run(
      "auto",
      (agreed) => api.request<LinkAnswer>(`${base}/link`, { method: "PATCH", body: { autoPush: on, ...(agreed ? { public: true } : {}) } }),
      () => toast(on ? "Your Syncs now go on to GitHub" : "Your Syncs stay in the project until you push"),
    );
  const unlink = () =>
    confirm.ask({
      title: "Remove the link?",
      text: `The project stops pushing to and pulling from ${link?.repository}. The repository on GitHub and the project’s code both stay as they are.`,
      label: "Remove link",
      cancel: "Keep it",
      action: async () => {
        await api.request(`${base}/link`, { method: "DELETE" });
        await refresh();
        toast("Link removed");
      },
    });

  const dialog = linking && view && <LinkDialog projectId={projectId} name={name} view={view} hasCode={!!overview.main} open onOpenChange={setLinking} />;

  if (!link)
    return (
      <section className={plain ? undefined : card}>
        {!plain && <Eyebrow>GitHub</Eyebrow>}
        {!mine ? (
          <Note className="mt-2">The project’s owner can link it to a repository. Everyone in the project can then push and pull with their own GitHub account.</Note>
        ) : !view.account || view.account.status === "reconnect" || lost ? (
          <div className="mt-2">
            <ConnectPrompt view={view} again={view.account?.status === "reconnect" || lost} />
          </div>
        ) : (
          <div className="mt-2 grid gap-2">
            <Note>Link the project to a repository. Push sends its commits there, Pull brings in what changed on GitHub.</Note>
            <div>
              <Button size="sm" onClick={() => setLinking(true)}>
                <FolderGit2 /> Link a repository
              </Button>
            </div>
          </div>
        )}
        {dialog}
      </section>
    );

  return (
    <section className={cn(!plain && card, "grid gap-3")}>
      {confirm.element}
      <div className="flex items-center justify-between gap-2">
        {plain ? <span /> : <Eyebrow>GitHub</Eyebrow>}
        {ready && (
          <Button variant="ghost" size="icon-xs" aria-label="Look at GitHub again" title="Look at GitHub again" disabled={!!busy} onClick={check}>
            <RefreshCw className={cn(busy === "check" && "animate-spin")} />
          </Button>
        )}
      </div>
      <div className="min-w-0">
        <a href={link.url} target="_blank" rel="noopener" className="flex min-w-0 items-center gap-1.5 text-md font-medium hover:underline">
          <FolderGit2 className="size-4 shrink-0 text-muted-foreground" />
          <span className="truncate">{link.repository}</span>
          <ExternalLink className="size-3 shrink-0 text-muted-foreground" />
        </a>
        <p className="mt-1 flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
          <Pill>
            <code className="font-mono">{link.branch}</code>
          </Pill>
          <Pill>
            {link.private ? <Lock className="mr-1 size-3" /> : <Globe className="mr-1 size-3" />} {link.private ? "Private" : "Public"}
          </Pill>
        </p>
      </div>
      <p className="text-md">
        {linkSays(link)}
        {link.checkedAt && <small className="text-xs text-muted-foreground"> · looked {ago(link.checkedAt)}</small>}
      </p>
      {link.pushError && (
        <p role="alert" className="flex items-start gap-2 rounded-md border border-amber/40 bg-amber/[0.06] px-3 py-2 text-sm">
          <TriangleAlert className="mt-0.5 size-4 shrink-0 text-amber" />
          <span>The push after the last Sync did not go through: {link.pushError}</span>
        </p>
      )}
      {ready ? (
        <div className="flex flex-wrap gap-1.5">
          <Button size="sm" variant={link.toPush && !link.toPull ? "default" : "outline"} disabled={!!busy || !overview.main} onClick={push}>
            <ArrowUpFromLine /> {busy === "push" ? "Pushing…" : link.toPush ? `Push ${link.toPush}` : "Push"}
          </Button>
          <Button size="sm" variant={link.toPull ? "default" : "outline"} disabled={!!busy} onClick={pull}>
            <ArrowDownToLine /> {busy === "pull" ? "Pulling…" : link.toPull ? `Pull ${link.toPull}` : "Pull"}
          </Button>
        </div>
      ) : (
        view && <ConnectPrompt view={view} again={view.account?.status === "reconnect" || lost} />
      )}
      {offer && (
        <div className="grid gap-2 rounded-md border px-3 py-2 text-sm">
          <p>{offer.message}</p>
          <div>
            {offer.pull ? (
              <Button asChild size="sm" variant="outline">
                <a href={offer.pull} target="_blank" rel="noopener">
                  <GitPullRequest /> Open the pull request <ExternalLink />
                </a>
              </Button>
            ) : (
              <Button size="sm" variant="outline" disabled={!!busy} onClick={openPull}>
                <GitPullRequest /> {busy === "pr" ? "Opening…" : "Open a pull request"}
              </Button>
            )}
          </div>
          {offer.pull && <Note>Settle it on GitHub and merge it there, then Pull here.</Note>}
        </div>
      )}
      {(link.mine || ready || link.autoPush) && (
        <div className="grid gap-2 border-t pt-3">
          {(ready || link.autoPush) && (
            <SwitchField
              id="code-auto-push"
              label="Push after your Syncs"
              description="When you or the model syncs one of your chats, all of the project’s commits go on to GitHub as you, other people’s too. The repository’s own checks then run on that code. Commits that change files under .github wait until someone presses Push. Everyone in the project chooses this for themselves, for this repository."
              checked={link.autoPush}
              onCheckedChange={setAuto}
              disabled={!!busy}
            />
          )}
          {link.mine && (
            <div className="flex flex-wrap gap-3">
              <Button variant="link" size="xs" className="h-auto px-0 text-muted-foreground" onClick={() => setLinking(true)} disabled={!ready}>
                Link another repository
              </Button>
              <Button variant="link" size="xs" className="h-auto px-0 text-muted-foreground" onClick={unlink}>
                Remove link
              </Button>
            </div>
          )}
        </div>
      )}
      {dialog}
    </section>
  );
}

function RepositoryRow({ repo, selected, onPick }: { repo: GithubRepository; selected: boolean; onPick: () => void }) {
  return (
    <li>
      <button type="button" role="radio" aria-checked={selected} onClick={onPick} className={cn("flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left hover:bg-accent", selected && "bg-secondary")}>
        <FolderGit2 className="size-4 shrink-0 text-muted-foreground" />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-md">{repo.fullName}</span>
          {repo.description && <small className="block truncate text-xs text-muted-foreground">{repo.description}</small>}
        </span>
        {repo.private ? <Lock className="size-3 shrink-0 text-muted-foreground" aria-label="Private" /> : <Pill>Public</Pill>}
        {!repo.canPush && <Pill>Read only</Pill>}
        {repo.pushedAt && <small className="shrink-0 text-xs text-faint">{ago(repo.pushedAt)}</small>}
      </button>
    </li>
  );
}

/** What POST /api/github/project answers: the project a repository is worked on in. */
export interface RepositoryProject {
  project: { id: string; name: string };
  link: CodeLink;
  /** Whether the project was made now, and whether the repository was. */
  made: boolean;
  created: boolean;
  pulled: number;
}

/** Links the project to a repository: one of the person's, or a new one. A project
 *  without code takes the repository's code as its own. Without a project (from a
 *  chat) the repository gets a project of its own, handed to `onPicked`. */
export function LinkDialog({
  projectId,
  name,
  view,
  hasCode,
  open,
  onOpenChange,
  onPicked,
}: {
  projectId?: string;
  name?: string;
  view: GithubView;
  hasCode: boolean;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onPicked?: (answer: RepositoryProject) => Promise<void> | void;
}) {
  const queries = useQueryClient();
  const repos = useGithubRepositories(open && githubReady(view));
  const [mode, setMode] = useState<"existing" | "new">(hasCode ? "new" : "existing");
  const [filter, setFilter] = useState("");
  const [picked, setPicked] = useState("");
  const [visibility, setVisibility] = useState("private");
  const shown = useMemo(() => {
    const needle = filter.trim().toLowerCase();
    return (repos.data?.repositories ?? []).filter((r) => !needle || r.fullName.toLowerCase().includes(needle)).slice(0, 60);
  }, [repos.data, filter]);
  // What is typed in the search box may be a repository that is not in the list.
  const typed = /^[\w.-]+\/[\w.-]+$/.test(filter.trim()) || /^https:\/\//.test(filter.trim()) ? filter.trim() : "";
  const owners = [repos.data?.login ?? view.account?.login ?? "", ...(repos.data?.accounts ?? []).filter((a) => a.organization).map((a) => a.login)].filter(Boolean);
  const cannotCreate = view.app && !view.app.createsRepositories;

  const submit = useSubmit(async (form) => {
    const branch = String(form.get("code-link-branch") || "").trim();
    const repository = picked || typed;
    if (mode === "existing" && !repository) throw new Error("Pick a repository");
    const body =
      mode === "new"
        ? { create: { owner: String(form.get("code-link-owner") || "") || undefined, name: String(form.get("code-link-name") || "").trim(), private: visibility === "private" } }
        : { repository, ...(branch ? { branch } : {}) };
    if (!projectId) {
      await onPicked?.(await api.request<RepositoryProject>("/api/github/project", { method: "POST", body }));
      onOpenChange(false);
      return;
    }
    const base = projectCodePath(projectId);
    const answer = await api.request<{ link: CodeLink; created: boolean; pulled?: number }>(`${base}/link`, { method: "PUT", body });
    // A project without code starts from the repository's.
    const said = answer.created ? (hasCode ? `Created ${answer.link.repository} and pushed the project’s code` : `Created ${answer.link.repository}`) : answer.pulled ? `Linked to ${answer.link.repository} and copied ${count(answer.pulled, "commit")}` : `Linked to ${answer.link.repository}`;
    await queries.invalidateQueries({ queryKey: codeKeys.all(projectId) });
    toast(said);
    onOpenChange(false);
  });

  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      wide
      title={projectId ? "Link a repository" : "Work on a repository"}
      description={
        !projectId
          ? "The chat goes into a project that holds the repository’s code. Its workspace starts from that code, and Push sends what you sync back to GitHub."
          : hasCode
            ? "The project pushes its commits to one branch of the repository and pulls what changes there."
            : "The repository’s code and history become the project’s. After that the project pushes to it and pulls from it."
      }
    >
      <form className="grid gap-4" onSubmit={submit.onSubmit}>
        <RadioGroup value={mode} onValueChange={(v) => setMode(v as "existing" | "new")} className="flex gap-4" aria-label="Which repository">
          <label className="flex items-center gap-2 text-md">
            <RadioGroupItem value="existing" /> One of yours
          </label>
          <label className="flex items-center gap-2 text-md">
            <RadioGroupItem value="new" /> A new one
          </label>
        </RadioGroup>
        {mode === "existing" ? (
          <div className="grid gap-2">
            <div className="relative">
              <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
              <Input
                aria-label="Find a repository"
                placeholder="Find a repository, or type owner/name"
                value={filter}
                onChange={(e) => {
                  setFilter(e.target.value);
                  setPicked("");
                }}
                className="pl-8"
                autoComplete="off"
                spellCheck={false}
              />
            </div>
            {repos.isLoading ? (
              <Note>Asking GitHub for your repositories…</Note>
            ) : repos.error ? (
              <FormError message={(repos.error as Error).message} />
            ) : (
              <ul role="radiogroup" aria-label="Repositories" className="max-h-64 overflow-auto rounded-md border p-1">
                {shown.map((r) => (
                  <RepositoryRow key={r.id} repo={r} selected={picked === r.fullName} onPick={() => setPicked(r.fullName)} />
                ))}
                {!shown.length && <li className="px-2 py-3 text-sm text-muted-foreground">{typed ? `Link ${typed} as typed.` : repos.data?.repositories.length ? "None match." : "Chat has not been given any repository yet."}</li>}
              </ul>
            )}
            <Note>
              {repos.data?.more && "There are more than are listed here; type owner/name for another. "}
              {view.app && (
                <>
                  Missing one?{" "}
                  <a href={view.app.installUrl} className="underline underline-offset-2">
                    Choose which repositories {view.app.name} may use
                  </a>
                  .
                </>
              )}
            </Note>
            <TextField id="code-link-branch" label="Branch (optional)" placeholder="The repository’s default branch" maxLength={200} autoComplete="off" spellCheck={false} className="max-w-xs" />
          </div>
        ) : (
          <div className="grid gap-3">
            {cannotCreate && (
              <Note>
                This server’s GitHub App may not create repositories.{" "}
                <a href="https://github.com/new" target="_blank" rel="noopener" className="underline underline-offset-2">
                  Create it on GitHub
                </a>
                , give {view.app?.name} access to it, then pick it under “One of yours”.
              </Note>
            )}
            <div className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] items-end gap-2">
              <div className="grid gap-1.5">
                <Label htmlFor="code-link-owner">Owner</Label>
                <Dropdown id="code-link-owner" name="code-link-owner" defaultValue={owners[0]}>
                  {owners.map((o) => (
                    <option key={o} value={o}>
                      {o}
                    </option>
                  ))}
                </Dropdown>
              </div>
              <span className="pb-2 text-muted-foreground">/</span>
              <TextField id="code-link-name" label="Repository" defaultValue={name ? slug(name) : ""} required maxLength={100} autoComplete="off" spellCheck={false} />
            </div>
            <div className="grid gap-1.5">
              <Label>Visibility</Label>
              <RadioGroup value={visibility} onValueChange={setVisibility} className="flex gap-4">
                <label className="flex items-center gap-2 text-md">
                  <RadioGroupItem value="private" /> Private
                </label>
                <label className="flex items-center gap-2 text-md">
                  <RadioGroupItem value="public" /> Public
                </label>
              </RadioGroup>
            </div>
            {hasCode && <Note>The project’s commits are pushed to it right away.</Note>}
          </div>
        )}
        <FormError message={submit.error} />
        <FormActions>
          <Button type="submit" disabled={submit.busy || (mode === "existing" && !picked && !typed)}>
            <FolderGit2 /> {!projectId ? (submit.busy ? "Getting it ready…" : mode === "new" ? "Create and work on it" : "Work on it") : submit.busy ? "Linking…" : mode === "new" ? "Create and link" : hasCode ? "Link" : "Link and copy its code"}
          </Button>
        </FormActions>
      </form>
    </FormDialog>
  );
}
