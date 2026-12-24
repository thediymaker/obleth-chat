"use client";

// Globus on Administration › System: the installation's Globus app (a confidential
// web app registered with Globus), its client ID and secret, and the redirect address
// to register. Each person connects their own Globus account under Settings ›
// Connections.

import { useQueryClient } from "@tanstack/react-query";
import { TriangleAlert } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { CopyField, DangerButton, DetailRow, FormError, Note, SaveRow, Section, TextField, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { count } from "@/lib/format";
import { type GlobusView, globusKey, useGlobus } from "@/lib/globus";

/** The administrator's form: the app's client ID and secret, and the address to register. */
function AppForm({ view, onDone }: { view: GlobusView; onDone?: () => void }) {
  const queries = useQueryClient();
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    const secret = String(form.get("globus-secret") || "");
    const answer = await api.request<GlobusView>("/api/globus/app", { method: "PUT", body: { clientId: String(form.get("globus-client") || "").trim(), ...(secret ? { clientSecret: secret } : {}) } });
    queries.setQueryData(globusKey, answer);
    if (answer.checked === false)
      toast(`${view.configured ? "Globus app saved" : "Globus is set up"}, but the client ID and secret could not be checked with Globus. If connecting fails, check both at app.globus.org.`);
    else toast(view.configured ? "Globus app saved" : "Globus is set up. People can connect their accounts now.");
    onDone?.();
  });
  return (
    <form onSubmit={onSubmit} className="grid gap-4">
      <ol className="grid list-decimal gap-1 pl-5 text-sm text-muted-foreground">
        <li>
          At app.globus.org, under Settings › Developers, register an app that is a confidential web app, <strong className="font-medium text-foreground">not a native app</strong>.
        </li>
        <li>Give it the redirect address below, exactly as written.</li>
        <li>Make a client secret for it, and enter the app’s client ID and that secret here.</li>
      </ol>
      {view.redirectUri && <CopyField id="globus-redirect" label="Redirect address" value={view.redirectUri} done="Redirect address copied" help="Globus sends people back here after they connect." />}
      {view.redirectAllowed === false && (
        <p role="alert" className="flex items-start gap-2 rounded-md border border-amber/40 bg-amber/[0.06] px-3 py-2 text-sm">
          <TriangleAlert className="mt-0.5 size-4 shrink-0 text-amber" />
          Globus takes only https addresses, or http on localhost. Set OBLETH_CHAT_ORIGIN to this server’s https address first.
        </p>
      )}
      <TextField id="globus-client" label="Client ID" defaultValue={view.clientId || ""} required placeholder="00000000-0000-0000-0000-000000000000" autoComplete="off" spellCheck={false} className="max-w-md" />
      <TextField
        id="globus-secret"
        label="Client secret"
        type="password"
        required={!view.configured}
        autoComplete="new-password"
        placeholder={view.configured ? "Leave empty to keep the saved secret" : ""}
        help="Kept encrypted on this server. It is never shown again."
        className="max-w-md"
      />
      <FormError message={error} />
      <SaveRow>
        {onDone && (
          <Button type="button" variant="ghost" onClick={onDone}>
            Cancel
          </Button>
        )}
        <Button type="submit" disabled={busy}>
          {view.configured ? "Save" : "Set up Globus"}
        </Button>
      </SaveRow>
    </form>
  );
}

/** The Globus card of Administration › System. Nothing where this server keeps no connections. */
export function GlobusSetupCard() {
  const { data: view } = useGlobus();
  const queries = useQueryClient();
  const confirm = useConfirm();
  const [changing, setChanging] = useState(false);
  if (!view) return null;
  const remove = () =>
    confirm.ask({
      title: "Remove Globus?",
      text: `It disappears from everyone’s chats. ${view.people ? `The Globus sign-ins of ${count(view.people, "person", "people")} are revoked at Globus and deleted, and transfer cards stop updating. ` : ""}Transfers already started go on at Globus.`,
      label: "Remove",
      cancel: "Keep it",
      action: async () => {
        queries.setQueryData(globusKey, await api.request<GlobusView>("/api/globus/app", { method: "DELETE" }));
        toast("Globus removed");
      },
    });
  return (
    <div data-card="globus">
      <Section title="Globus" description="Lets people move data between storage systems with Globus from their chats. Each person connects their own Globus account under Settings › Connections; everything runs as them.">
        {confirm.element}
        {!view.configured || changing ? (
          <AppForm view={view} onDone={view.configured ? () => setChanging(false) : undefined} />
        ) : (
          <div className="grid gap-3">
            <div className="border-t border-line-soft">
              <DetailRow label="Client ID">
                <code className="font-mono text-sm" title={view.clientId}>
                  {view.clientId}
                </code>
              </DetailRow>
              <DetailRow label="Sign-ins">{count(view.people ?? 0, "person", "people")} connected</DetailRow>
            </div>
            {view.redirectUri && <CopyField id="globus-redirect" label="Redirect address" value={view.redirectUri} done="Redirect address copied" help="Registered with the app at Globus, exactly as written." />}
            <div className="flex flex-wrap gap-1.5">
              <Button size="xs" variant="outline" onClick={() => setChanging(true)}>
                Change app
              </Button>
              <DangerButton size="xs" onClick={remove}>
                Remove Globus
              </DangerButton>
            </div>
            <Note>A new client ID signs everyone out of Globus here: their sign-ins belong to the old app, so they connect again.</Note>
          </div>
        )}
      </Section>
    </div>
  );
}
