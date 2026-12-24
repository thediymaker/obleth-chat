"use client";

// GitHub from a chat. The composer's GitHub button shows the repository the chat
// works on. A chat outside a project picks one of the person's repositories, or
// makes a new one, and goes into the project that holds its code; a chat in a
// project sees the project's link, with Push and Pull. Nothing shows until GitHub
// is set up on this server.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { FolderGit2 } from "lucide-react";
import Link from "next/link";
import { useState } from "react";
import { toast } from "sonner";
import { useChat } from "@/components/chat/chat-provider";
import { FormDialog, FormError, Note } from "@/components/manage/kit";
import { moveChat } from "@/components/projects/api";
import { useChatProject } from "@/components/projects/chat-project";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { chatDraft } from "@/lib/chat/chat-draft";
import { githubReady, useGithub } from "@/lib/code/github";
import { type CodeOverview, chatCodeKey, codeHref, projectCodePath } from "@/lib/code/model";
import { keys, useFeature } from "@/lib/queries";
import { cn } from "@/lib/utils";
import { codeKeys } from "./export-dialog";
import { ConnectPrompt, GithubCard, LinkDialog, type RepositoryProject } from "./github-link";

/** Whether a chat can be given a repository here: code is on and GitHub is set up. */
function useGithubInChats() {
  const on = useFeature("code");
  const { data: view } = useGithub();
  return on && view?.available && view.app ? view : null;
}

/** Puts the chat (or the chat about to start) in the project a repository is worked on in. */
function usePlaceChat(conversationId: string | null) {
  const client = useQueryClient();
  const store = useChat();
  return async ({ project, link, made }: RepositoryProject) => {
    if (conversationId) await moveChat(client, conversationId, project.id);
    else chatDraft.setProject(project.id);
    await client.invalidateQueries({ queryKey: keys.projects });
    if (conversationId) void client.invalidateQueries({ queryKey: chatCodeKey(conversationId) });
    toast(`${conversationId ? "This chat" : "The new chat"} works on ${link.repository}${made ? `, in the new project “${project.name}”` : `, in the project “${project.name}”`}`);
    // The model reaches the repository's code in a workspace, which starts from it.
    const has = conversationId ? store.workspace.has(conversationId) : store.workspaceDraft;
    if (store.workspace.enabled() && !has && !store.streaming) void store.run(() => store.toggleWorkspace());
  };
}

/** The dialog behind the button: pick a repository, or see the project's link. */
function RepositoryDialog({ conversationId, open, onOpenChange }: { conversationId: string | null; open: boolean; onOpenChange: (open: boolean) => void }) {
  const view = useGithubInChats();
  const project = useChatProject(conversationId);
  const overview = useProjectLink(project?.id, open);
  const place = usePlaceChat(conversationId);
  if (!view || !open || project === undefined) return null;
  const ready = githubReady(view);
  if (!project)
    return ready ? (
      <LinkDialog view={view} hasCode={false} open onOpenChange={onOpenChange} onPicked={place} />
    ) : (
      <FormDialog open onOpenChange={onOpenChange} title="GitHub" description="Work on one of your repositories from this chat.">
        <ConnectPrompt view={view} again={view.account?.status === "reconnect"} />
      </FormDialog>
    );
  const o = overview.data;
  // An owner whose project has no link yet goes straight to picking one.
  if (o && !o.link && project.mine && ready) return <LinkDialog projectId={project.id} name={project.name} view={view} hasCode={!!o.main} open onOpenChange={onOpenChange} />;
  return (
    <FormDialog open onOpenChange={onOpenChange} title="GitHub" description={o?.link ? `The project “${project.name}” is linked to a repository. Sync shares this chat’s changes with the project; Push sends them on.` : `This chat is in the project “${project.name}”.`}>
      <div className="grid gap-3">
        {o ? <GithubCard plain projectId={project.id} name={project.name} overview={o} mine={project.mine} /> : overview.error ? <FormError message={(overview.error as Error).message} /> : <Note>Loading…</Note>}
        <div>
          <Button asChild variant="link" size="xs" className="h-auto px-0 text-muted-foreground">
            <Link href={codeHref(project.id)}>Open the project’s Code tab</Link>
          </Button>
        </div>
      </div>
    </FormDialog>
  );
}

/** A project's code overview, which carries its link: the Code tab's own query. */
function useProjectLink(projectId: string | undefined, enabled: boolean) {
  return useQuery({
    queryKey: [...codeKeys.all(projectId ?? ""), "overview"],
    queryFn: () => api.request<CodeOverview>(projectCodePath(projectId!)),
    enabled: enabled && !!projectId,
    staleTime: 15_000,
  });
}

/** The composer's GitHub button. */
export function RepositoryButton({ conversationId }: { conversationId: string | null }) {
  const store = useChat();
  const view = useGithubInChats();
  const project = useChatProject(conversationId);
  const temporary = conversationId ? !!store.active?.temporary : !!store.temporaryDraft;
  const shown = !!view && !temporary;
  const link = useProjectLink(project?.id, shown).data?.link ?? null;
  const [open, setOpen] = useState(false);
  if (!shown) return null;
  return (
    <>
      <Button
        type="button"
        variant="ghost"
        size="xs"
        className={cn("rounded-full", link && "bg-secondary text-foreground")}
        title={link ? `Works on ${link.repository} on GitHub` : project ? "Link this chat’s project to a GitHub repository" : "Work on one of your GitHub repositories"}
        aria-label={link ? `GitHub: ${link.repository}` : "GitHub"}
        onClick={() => setOpen(true)}
      >
        <FolderGit2 />
        <span className="hidden max-w-36 truncate sm:inline">{link ? link.name : "GitHub"}</span>
        {!!link?.toPush && <span className="rounded-full bg-background px-1.5 text-2xs leading-4 font-medium">{link.toPush}</span>}
      </Button>
      <RepositoryDialog conversationId={conversationId} open={open} onOpenChange={setOpen} />
    </>
  );
}

/** "Work on a GitHub repository", for a chat that is in no project (the Git tab). */
export function RepositoryChoice({ conversationId }: { conversationId: string }) {
  const view = useGithubInChats();
  const [open, setOpen] = useState(false);
  if (!view) return null;
  return (
    <>
      <Button size="sm" onClick={() => setOpen(true)}>
        <FolderGit2 /> Work on a GitHub repository
      </Button>
      <RepositoryDialog conversationId={conversationId} open={open} onOpenChange={setOpen} />
    </>
  );
}
