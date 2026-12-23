"use client";

// GitHub on Settings › Connections. A person connects their GitHub account once and
// chooses the repositories Chat may use; after that, linking a project, pushing and
// pulling need no token. Before anyone can, an administrator registers this server
// with GitHub once (GitHub's rule for every site with a Connect button): one button,
// GitHub shows what it is about to create, and they come back. That registration gives
// nobody access to anyone's account; each connection is the person's own.

import { useQueryClient } from "@tanstack/react-query";
import { ArrowRight, Check, ChevronRight, ExternalLink, FolderGit2, TriangleAlert } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { CheckField, CopyField, DangerButton, FormActions, FormError, Note, Pill, Section, TextField, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { api } from "@/lib/api";
import { type GithubView, connectGithub, createGithubApp, githubKey, useGithub } from "@/lib/code/github";
import { useSession } from "@/lib/session";

const ABOUT = "Link a project’s code to a repository, then push to it and pull from it without a token each time. Chat acts on GitHub as you, and only on the repositories you give it.";

function More({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <Collapsible>
      <CollapsibleTrigger className="group flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground">
        <ChevronRight className="size-3.5 transition-transform group-data-[state=open]:rotate-90" /> {label}
      </CollapsibleTrigger>
      <CollapsibleContent className="pt-3">{children}</CollapsibleContent>
    </Collapsible>
  );
}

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
      text:
        account?.kind === "token"
          ? "Chat deletes your saved token. The token itself stays valid at GitHub until you remove it there. Projects keep their links; you connect again to push or pull."
          : "Chat asks GitHub to take back its access to your account and deletes what it kept. Projects keep their links; you connect again to push or pull.",
      label: "Disconnect",
      cancel: "Keep it",
      action: async () => {
        const answer = await api.request<GithubView>("/api/github/account", { method: "DELETE" });
        queries.setQueryData(githubKey, answer);
        void queries.invalidateQueries({ queryKey: githubKey });
        toast(account?.kind === "app" && answer.revoked === false ? "Disconnected. GitHub could not be reached to take back access; you can do that at GitHub under Settings › Applications." : "GitHub disconnected");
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
              {account.kind === "token" && <span className="text-muted-foreground"> · with a saved token</span>}
            </span>
          </p>
          {account.kind === "app" && (
            <Button asChild size="xs" variant="outline">
              <a href={view.app.installUrl}>
                Choose repositories <ExternalLink />
              </a>
            </Button>
          )}
        </div>
      )}
      {account.kind === "app" && account.status === "connected" && <Note>Chat reaches only the repositories you chose for {view.app.name} on GitHub. Add or remove them there any time.</Note>}
      {account.kind === "token" && account.status === "connected" && (
        <div>
          <Button size="xs" variant="outline" onClick={go} disabled={busy}>
            Connect with {view.app.name} instead <ArrowRight />
          </Button>
        </div>
      )}
      <div>
        <DangerButton size="xs" onClick={disconnect}>
          Disconnect
        </DangerButton>
      </div>
    </div>
  );
}

/** The administrator's side: making the server's GitHub App, or entering one. */
function AppSetup({ view }: { view: GithubView }) {
  const queries = useQueryClient();
  const [creates, setCreates] = useState(true);
  const create = useSubmit(async (form) => {
    await createGithubApp(String(form.get("github-org") || "").trim(), creates);
  });
  const manual = useSubmit(async (form) => {
    const answer = await api.request<GithubView>("/api/github/app", {
      method: "PUT",
      body: { slug: String(form.get("github-slug") || "").trim(), clientId: String(form.get("github-client") || "").trim(), clientSecret: String(form.get("github-secret") || "") },
    });
    queries.setQueryData(githubKey, answer);
    toast("The GitHub App is set up. People can connect their accounts now.");
  });
  return (
    <div className="grid gap-4">
      <form onSubmit={create.onSubmit} className="grid gap-3">
        <Note>
          GitHub wants every site that offers a Connect GitHub button to be registered with it once, as a GitHub App. Do that here: GitHub shows the app, you press Create, and you come back with it set up. After that each person connects their own GitHub account and chooses their own
          repositories.
        </Note>
        <Note>
          The registration gives you and other administrators no access to anyone’s GitHub. Chat acts only as the person who connected, on the repositories they chose: it may read and write their code, open pull requests and change workflow files. It gets no webhook, and Chat keeps no
          private key of the app.
        </Note>
        <TextField id="github-org" label="Organization that owns the app (optional)" placeholder="Your own account" maxLength={39} autoComplete="off" spellCheck={false} className="max-w-md" help="Leave empty to make it under your own GitHub account. This only says who can edit or delete the app at GitHub." />
        <CheckField
          id="github-creates"
          checked={creates}
          onCheckedChange={setCreates}
          label="Let Chat create repositories"
          description="Asks for GitHub’s Administration permission on the repositories people choose. Without it, people create a repository on GitHub first and then pick it here."
        />
        <FormError message={create.error} />
        <div>
          <Button type="submit" size="sm" disabled={create.busy}>
            Create the GitHub App <ArrowRight />
          </Button>
        </div>
      </form>
      <More label="Already registered an app at GitHub yourself? Enter it">
        <form onSubmit={manual.onSubmit} className="grid gap-3">
          <Note>
            Register a GitHub App with user authorization, these addresses, no webhook, and the repository permissions Contents (read and write), Metadata (read), Pull requests (read and write) and Workflows (read and write). Allow any account to install it, so people can add it to their own.
          </Note>
          {view.setup && (
            <>
              <CopyField id="github-homepage" label="Homepage URL" value={view.setup.homepage} done="Address copied" />
              <CopyField id="github-callback" label="Callback URL" value={view.setup.callbackUrl} done="Address copied" help="GitHub sends people back here after they connect." />
              <CopyField id="github-setup" label="Setup URL" value={view.setup.setupUrl} done="Address copied" help="With “Redirect on update” on: where people land after choosing repositories." />
            </>
          )}
          <TextField id="github-slug" label="The app’s address or short name" required placeholder="https://github.com/apps/…" autoComplete="off" spellCheck={false} className="max-w-md" />
          <TextField id="github-client" label="Client ID" required autoComplete="off" spellCheck={false} className="max-w-md" />
          <TextField id="github-secret" label="Client secret" type="password" required autoComplete="new-password" help="Kept encrypted on this server. It is never shown again." className="max-w-md" />
          <FormError message={manual.error} />
          <FormActions cancel={false} className="justify-start">
            <Button type="submit" size="sm" variant="outline" disabled={manual.busy}>
              Save app
            </Button>
          </FormActions>
        </form>
      </More>
    </div>
  );
}

/** GitHub on the Connections page. */
export function GithubSection() {
  const { isAdmin } = useSession();
  const { data: view } = useGithub();
  const queries = useQueryClient();
  const confirm = useConfirm();
  // Until an administrator has registered the server, there is nothing for anyone else here.
  if (!view?.available || (!view.app && !isAdmin)) return null;
  const remove = () =>
    confirm.ask({
      title: "Remove the GitHub App?",
      text: "Everyone who connected through it has to connect again once GitHub is set up anew. Projects keep their links. The app itself stays at GitHub until you delete it there.",
      label: "Remove",
      cancel: "Keep it",
      action: async () => {
        queries.setQueryData(githubKey, await api.request<GithubView>("/api/github/app", { method: "DELETE" }));
        toast("GitHub App removed");
      },
    });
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
      <Account view={view} confirm={confirm} />
      {isAdmin && (
        <div className={view.app ? "grid gap-3 border-t pt-4" : "grid gap-3"}>
          <h3 className="text-md font-medium">{view.app ? "This server’s registration at GitHub" : "Set up once for this server"}</h3>
          {view.app ? (
            <>
              <Note>
                <a href={view.app.url} target="_blank" rel="noopener" className="font-medium text-foreground underline underline-offset-2">
                  {view.app.name}
                </a>{" "}
                · {view.app.createsRepositories ? "may create repositories" : "may not create repositories"}
              </Note>
              <div>
                <DangerButton size="xs" onClick={remove}>
                  Remove the app
                </DangerButton>
              </div>
            </>
          ) : (
            <AppSetup view={view} />
          )}
        </div>
      )}
    </Section>
  );
}
