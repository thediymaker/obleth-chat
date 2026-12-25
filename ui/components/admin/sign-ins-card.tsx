"use client";

// Administration › System › Sign-ins: after how many days without use a sign-in ends by
// itself. Endpoint in api/src/auth/idle.rs.

import { toast } from "sonner";
import { FormError, Note, NumberRow, SaveRow, Section, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { count } from "@/lib/format";

export interface SignInSettings {
  idleDays: number | null;
  /** How long a new sign-in lasts at most, used or not. */
  sessionHours: number;
}

/** "12 hours", or "90 days" when the hours make whole days. */
const lasting = (hours: number) => (hours % 24 ? count(hours, "hour") : count(hours / 24, "day"));

export function SignInsCard({ signIns: s, onSaved }: { signIns: SignInSettings; onSaved: (s: SignInSettings) => void }) {
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    const days = String(form.get("sign-ins-idle") ?? "").trim();
    onSaved(await api.request<SignInSettings>("/api/admin/sign-ins", { method: "PUT", body: { idleDays: days ? Number(days) : null } }));
    toast("Sign-in settings saved");
  });
  return (
    <Section title="Sign-ins" description="Private windows, cleared cookies and old computers leave sign-ins behind. Those nobody uses can end by themselves.">
      <form onSubmit={onSubmit} className="grid gap-3">
        <NumberRow
          id="sign-ins-idle"
          label="End unused sign-ins after"
          unit="days"
          min={1}
          max={365}
          step={1}
          placeholder="Never"
          defaultValue={s.idleDays ?? ""}
          help="The person signs in again; their chats and files stay. A sign-in that an API token or a routine still uses counts as used, and a single sign-on one can stay until the API tokens made in it expire."
        />
        {s.sessionHours > 0 && (
          <Note>
            Used or not, a new sign-in on this server lasts {lasting(s.sessionHours)} at most (<code>OBLETH_CHAT_SESSION_HOURS</code>).
            {s.idleDays != null && s.idleDays * 24 >= s.sessionHours && " New ones expire before this limit is reached, so it only ends older ones that were made to last longer."}
          </Note>
        )}
        <FormError message={error} />
        <SaveRow>
          <Button type="submit" disabled={busy}>
            Save
          </Button>
        </SaveRow>
      </form>
    </Section>
  );
}
