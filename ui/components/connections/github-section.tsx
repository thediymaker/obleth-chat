"use client";

// GitHub on Settings › Connections: a person's own GitHub account. They connect it
// once and choose the repositories Chat may use; after that, linking a project,
// pushing and pulling need no token. The section shows once this server is registered
// with GitHub, which an administrator does once under Administration › System (see
// components/admin/github-card.tsx); until then an administrator is pointed there
// and nobody else sees anything.

import { useQueryClient } from "@tanstack/react-query";
import { ArrowRight, Check, ExternalLink, FolderGit2, TriangleAlert } from "lucide-react";
import Link from "next/link";
import { useState } from "react";
import { toast } from "sonner";
import { DangerButton, Note, Pill, Section, useConfirm } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { GITHUB_SETUP, type GithubView, connectGithub, githubKey, useGithub } from "@/lib/code/github";
import { useSession } from "@/lib/session";

const ABOUT = "Link a project’s code to a repository, then push to it and pull from it without a token each time. Chat acts on GitHub as you, and only on the repositories you give it.";

/** The person's own GitHub account. */
function Account({ view, confirm }: { view: GithubView; confirm: ReturnType<typeof useConfirm> }) {
  const queries = useQueryClient();
  const [busy, setBusy] = useState(false);
  const go = async () => {
    setBusy(true);
    try {
      await connectGithub();
    } catch (e) {
      toast((e as Error).message);
      setBusy(false);
    }
  };
  const account = view.account;
  const disconnect = () =>
    confirm.ask({
      title: "Disconnect GitHub?",
      text: "Chat asks GitHub to take back its access to your account and deletes what it kept. Projects keep their links; you connect again to push or pull.",
      label: "Disconnect",
      cancel: "Keep it",
      action: async () => {
        const answer = await api.request<GithubView>("/api/github/account", { method: "DELETE" });
        queries.setQueryData(githubKey, answer);
        void queries.invalidateQueries({ queryKey: githubKey });
        toast(answer.revoked === false ? "Disconnected. GitHub did not confirm that Chat’s access is gone; you can remove it at GitHub under Settings › Applications." : "GitHub disconnected");
      },
    });
  if (!view.app) return null;
  if (!account)
    return (
      <div className="flex flex-wrap items-center gap-3 rounded-md border border-dashed p-3">
        <p className="min-w-0 grow basis-60 text-sm">Not connected. GitHub asks you to sign in and to allow {view.app.name}; you then choose which repositories it may use.</p>
        <Button size="sm" onClick={go} disabled={busy}>
          Connect GitHub <ArrowRight />
        </Button>
      </div>
    );
  return (
    <div className="grid gap-3">
      {account.status === "reconnect" ? (
        <div role="alert" className="flex flex-wrap items-center gap-3 rounded-md border border-amber/40 bg-amber/[0.06] p-3">
          <p className="flex min-w-0 grow basis-60 items-start gap-2 text-sm">
            <TriangleAlert className="mt-0.5 size-4 shrink-0 text-amber" />
            <span>
              Your GitHub connection as <strong className="font-medium break-all">{account.login}</strong> has ended. It was taken back at GitHub, went unused for six months, or this server’s GitHub App changed. Connect again to push and pull.
            </span>
          </p>
          <Button size="sm" onClick={go} disabled={busy}>
            Connect again <ArrowRight />
          </Button>
        </div>
      ) : (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border px-3 py-2 text-sm">
          <p className="inline-flex min-w-0 items-center gap-2">
            <Check className="size-3.5 shrink-0 text-success" />
            <span className="min-w-0 break-all">
              Connected as <strong className="font-medium">{account.login}</strong>
            </span>
          </p>
          <Button asChild size="xs" variant="outline">
            <a href={view.app.installUrl}>
              Choose repositories <ExternalLink />
            </a>
          </Button>
        </div>
      )}
      {account.status === "connected" && <Note>Chat reaches only the repositories you chose for {view.app.name} on GitHub. Add or remove them there any time.</Note>}
      <div>
        <DangerButton size="xs" onClick={disconnect}>
          Disconnect
        </DangerButton>
      </div>
    </div>
  );
}

/** GitHub on the Connections page. */
export function GithubSection() {
  const { isAdmin } = useSession();
  const { data: view } = useGithub();
  const confirm = useConfirm();
  // Until an administrator has registered the server, there is nothing for anyone else here.
  if (!view?.available || (!view.app && !isAdmin)) return null;
  return (
    <Section
      className="mb-8"
      title={
        <span className="inline-flex flex-wrap items-center gap-1.5">
          <FolderGit2 className="size-4 text-muted-foreground" /> GitHub {view.app && <Pill>Shared</Pill>}
        </span>
      }
      description={ABOUT}
    >
      {confirm.element}
      {view.app ? (
        <Account view={view} confirm={confirm} />
      ) : (
        <Note>
          GitHub is not set up on this server yet.{" "}
          <Link href={GITHUB_SETUP} className="underline underline-offset-2">
            Set it up once in Administration › System
          </Link>
          ; after that everyone connects their own account here.
        </Note>
      )}
    </Section>
  );
}
