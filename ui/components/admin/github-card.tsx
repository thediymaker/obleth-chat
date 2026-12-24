"use client";

// GitHub on Administration › System: this server's registration with GitHub. GitHub
// wants every site that offers a Connect GitHub button registered once, as a GitHub
// App: one button here, GitHub shows what it is about to create, and the
// administrator comes back with it set up (or enters an app registered by hand).
// The registration gives nobody access to anyone's account; each person connects
// their own under Settings › Connections or from a chat.

import { useQueryClient } from "@tanstack/react-query";
import { ArrowRight, ChevronRight } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { CheckField, CopyField, DangerButton, FormActions, FormError, Note, Section, TextField, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { api } from "@/lib/api";
import { type GithubView, createGithubApp, githubKey, useGithub } from "@/lib/code/github";

/** Brings a card into view when the address names it (?show=github, ?show=globus). */
export function useAnchor(id: string, ready: boolean) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (ready && new URLSearchParams(window.location.search).get("show") === id) ref.current?.scrollIntoView?.({ block: "start" });
  }, [id, ready]);
  return ref;
}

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


/** The administrator's side: making the server's GitHub App, or entering one. */
function AppSetup({ view }: { view: GithubView }) {
  const queries = useQueryClient();
  const [creates, setCreates] = useState(false);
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
          description="Asks for GitHub’s Administration permission on the repositories people choose, which also allows deleting them and changing their settings and who may use them. Without it, people create a repository on GitHub first and then pick it here."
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

/** The GitHub card of Administration › System. Nothing where this server keeps no connections. */
export function GithubSetupCard() {
  const { data: view } = useGithub();
  const queries = useQueryClient();
  const confirm = useConfirm();
  const anchor = useAnchor("github", !!view?.available);
  if (!view?.available) return null;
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
    <div ref={anchor} data-card="github" className="scroll-mt-4">
      <Section title="GitHub" description={view.app ? "This server is registered with GitHub. People connect their own accounts under Settings › Connections, or with the GitHub button in a chat." : "Lets people connect their own GitHub accounts and link projects to repositories. Set up once for this server."}>
        {confirm.element}
        {view.app ? (
          <div className="grid gap-3">
            <Note>
              <a href={view.app.url} target="_blank" rel="noopener" className="font-medium text-foreground underline underline-offset-2">
                {view.app.name}
              </a>{" "}
              · {view.app.createsRepositories ? "may create repositories" : "may not create repositories"}
            </Note>
            {view.app.createsRepositories && <Note>For that it has GitHub’s Administration permission, which also allows deleting the repositories people chose. To take it back, set Administration to “No access” in the app’s permissions at GitHub.</Note>}
            <Note>The registration gives administrators no access to anyone’s GitHub. Chat acts only as the person who connected, on the repositories they chose.</Note>
            <div>
              <DangerButton size="xs" onClick={remove}>
                Remove the app
              </DangerButton>
            </div>
          </div>
        ) : (
          <AppSetup view={view} />
        )}
      </Section>
    </div>
  );
}
