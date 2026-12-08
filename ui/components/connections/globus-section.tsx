"use client";

// Globus on Settings › Connections. A person connects their own Globus account here,
// sees whom they are connected as, connects again when Globus ends the sign-in,
// disconnects, and switches Globus off for their chats. An administrator also sets
// up the installation's Globus app (a confidential web app registered with Globus)
// and sees the redirect address to register. Until an administrator has, people see
// nothing about Globus.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowLeftRight, ArrowRight, Check, TriangleAlert } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { continueToGlobus } from "@/components/chat/transfer-card";
import { CopyField, DangerButton, FormActions, FormError, Note, Pill, Section, SwitchField, TextField, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api, ApiError } from "@/lib/api";
import { count } from "@/lib/format";
import { useCapabilities } from "@/lib/queries";
import { useSession } from "@/lib/session";

/** Globus as GET /api/globus answers for this person. */
export interface GlobusView {
  configured: boolean;
  connectionId?: string;
  enabled?: boolean;
  optedOut?: boolean;
  account?: { state: "none" | "connected" | "reconnect"; identity?: string | null; name?: string | null };
  /** Only for administrators. */
  clientId?: string;
  hasSecret?: boolean;
  redirectUri?: string;
  redirectAllowed?: boolean;
  people?: number;
  /** After Disconnect: whether Globus took the revocation. */
  revoked?: boolean;
  /** After saving the app: whether Globus was reached to check its client ID and secret. */
  checked?: boolean;
}

export const globusKey = ["globus"] as const;

export function useGlobus() {
  const signedIn = useSession().phase === "ready";
  const on = !!useCapabilities().data?.features?.connections;
  return useQuery({
    queryKey: globusKey,
    queryFn: () => api.request<GlobusView>("/api/globus"),
    enabled: signedIn && on,
    retry: (failures, error) => !(error instanceof ApiError && error.code === "feature_off") && failures < 2,
  });
}

const ABOUT = "Move data between storage systems with Globus. In a chat, the model can find collections, look in folders and start transfers as your Globus account; starting or cancelling a transfer asks you first, unless the chat is in Auto mode or you allowed it for that chat. Globus moves the data: Chat holds none of it.";

/** The administrator's form: the app's client ID and secret, and the address to register. */
function AppForm({ view, onDone }: { view: GlobusView; onDone?: () => void }) {
  const queries = useQueryClient();
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    const secret = String(form.get("globus-secret") || "");
    const answer = await api.request<GlobusView>("/api/globus/app", { method: "PUT", body: { clientId: String(form.get("globus-client") || "").trim(), ...(secret ? { clientSecret: secret } : {}) } });
    queries.setQueryData(globusKey, answer);
    if (answer.checked === false)
      toast(`${view.configured ? "Globus app saved" : "Globus is set up"}, but Globus could not be reached to check the client ID and secret. If connecting fails, check both at app.globus.org.`);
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
      <FormActions>
        {onDone && (
          <Button type="button" variant="ghost" onClick={onDone}>
            Cancel
          </Button>
        )}
        <Button type="submit" disabled={busy}>
          {view.configured ? "Save" : "Set up Globus"}
        </Button>
      </FormActions>
    </form>
  );
}

/** The person's own Globus account: connect, connect again, disconnect, on or off. */
function Account({ view, confirm }: { view: GlobusView; confirm: ReturnType<typeof useConfirm> }) {
  const queries = useQueryClient();
  const [busy, setBusy] = useState(false);
  const account = view.account?.state ?? "none";
  const who = view.account?.identity || view.account?.name || "your Globus account";
  const go = async () => {
    setBusy(true);
    await continueToGlobus({ scopes: [], parameters: {} });
    setBusy(false);
  };
  const disconnect = () =>
    confirm.ask({
      title: "Disconnect Globus?",
      text: "Chat asks Globus to revoke its access to your account and deletes what it kept. Transfers already started go on at Globus; their cards in your chats stop updating.",
      label: "Disconnect",
      cancel: "Keep it",
      action: async () => {
        const answer = await api.request<GlobusView>("/api/globus/account", { method: "DELETE" });
        queries.setQueryData(globusKey, answer);
        toast(answer.revoked === false ? "Disconnected. Globus could not be reached to revoke access; you can revoke it at app.globus.org under Settings › Consents." : "Globus disconnected");
      },
    });
  const toggle = async (on: boolean) => {
    try {
      await api.request(`/api/connections/${encodeURIComponent(view.connectionId!)}`, { method: "PATCH", body: { optedOut: !on } });
      queries.setQueryData<GlobusView>(globusKey, (old) => (old ? { ...old, optedOut: !on } : old));
      toast(on ? "Globus is on in your chats" : "Globus is off in your chats");
    } catch (e) {
      toast((e as Error).message);
    }
  };
  if (account === "none")
    return (
      <div className="flex flex-wrap items-center gap-3 rounded-md border border-dashed p-3">
        <p className="min-w-0 grow basis-60 text-sm">Not connected. Connect your Globus account to use it in your chats. Globus asks you to sign in and to allow Chat.</p>
        <Button size="sm" onClick={go} disabled={busy}>
          Connect <ArrowRight />
        </Button>
      </div>
    );
  return (
    <div className="grid gap-3">
      {account === "reconnect" ? (
        <div role="alert" className="flex flex-wrap items-center gap-3 rounded-md border border-amber/40 bg-amber/[0.06] p-3">
          <p className="flex min-w-0 grow basis-60 items-start gap-2 text-sm">
            <TriangleAlert className="mt-0.5 size-4 shrink-0 text-amber" />
            <span>
              Your Globus sign-in as <strong className="font-medium break-all">{who}</strong> has ended. It was revoked, or not used for six months. Connect again to keep using Globus.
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
              Connected as <strong className="font-medium">{who}</strong>
            </span>
          </p>
        </div>
      )}
      {account === "connected" && (
        <SwitchField id="globus-on" label="Use Globus in my chats" description="Off keeps its tools out of your chats. Your account stays connected." checked={!view.optedOut} onCheckedChange={toggle} />
      )}
      <div>
        <DangerButton size="xs" onClick={disconnect}>
          Disconnect
        </DangerButton>
      </div>
    </div>
  );
}

/** Globus on the Connections page: nothing until it is set up, except for administrators. */
export function GlobusSection() {
  const { isAdmin } = useSession();
  const { data: view } = useGlobus();
  const queries = useQueryClient();
  const confirm = useConfirm();
  const [changing, setChanging] = useState(false);
  if (!view || (!view.configured && !isAdmin)) return null;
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
    <Section
      className="mb-8"
      title={
        <span className="inline-flex flex-wrap items-center gap-1.5">
          <ArrowLeftRight className="size-4 text-muted-foreground" /> Globus {view.configured && <Pill>Shared</Pill>}
        </span>
      }
      description={view.configured ? ABOUT : "Let people move data between storage systems with Globus from their chats. Each person connects their own Globus account; everything runs as them."}
    >
      {confirm.element}
      {view.configured && <Account view={view} confirm={confirm} />}
      {isAdmin && (
        <div className="grid gap-3 border-t pt-4">
          <h3 className="text-md font-medium">Globus app</h3>
          {!view.configured || changing ? (
            <AppForm view={view} onDone={view.configured ? () => setChanging(false) : undefined} />
          ) : (
            <>
              <Note>
                Client ID <code className="font-mono break-all text-foreground">{view.clientId}</code> · {count(view.people ?? 0, "person", "people")} connected
              </Note>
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
            </>
          )}
        </div>
      )}
    </Section>
  );
}
