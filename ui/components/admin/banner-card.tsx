"use client";

// Administration › System › Banner: the one line at the top of every page, for an
// announcement or a note.

import { toast } from "sonner";
import { Columns, FormError, SaveRow, Section, SelectField, SwitchRow, TextField, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";

export interface BannerSettings {
  text: string;
  link?: { label: string; url: string } | null;
  tone?: "info" | "warning";
  signedOut?: boolean;
  dismissible?: boolean;
  updatedAt?: string;
}
/** The banner form's body; a link needs both its text and its address. */
export function bannerBody(form: FormData) {
  const label = String(form.get("banner-link-label") || "").trim();
  const url = String(form.get("banner-link-url") || "").trim();
  if (!label !== !url) throw new Error("A link needs both its text and its address.");
  return {
    text: String(form.get("banner-text") ?? ""),
    link: url ? { label, url } : null,
    tone: String(form.get("banner-tone") || "info"),
    signedOut: form.get("banner-signed-out") === "on",
    dismissible: form.get("banner-dismissible") === "on",
  };
}

export function BannerCard({ banner: b, onSaved }: { banner: BannerSettings; onSaved: (b: BannerSettings) => void }) {
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    const saved = await api.request<BannerSettings>("/api/admin/banner", { method: "PATCH", body: bannerBody(form) });
    onSaved(saved);
    toast(saved.text ? "Banner saved" : "Banner turned off");
  });
  return (
    <Section
      title="Banner"
      description="One line at the top of every page, for an announcement or a note such as that Chat is in development. People see a change the next time they load Chat."
    >
      <form onSubmit={onSubmit} className="grid gap-4">
        <TextField
          id="banner-text"
          label="Text"
          maxLength={200}
          placeholder="No banner"
          defaultValue={b.text}
          help="Leave blank to show no banner. Keep it short: the top bar shows one line, and the rest when someone points at it."
        />
        <Columns>
          <TextField id="banner-link-label" label="Link text" maxLength={40} placeholder="Optional" defaultValue={b.link?.label || ""} />
          <TextField id="banner-link-url" label="Link address" type="url" maxLength={2048} placeholder="https://" spellCheck={false} autoComplete="off" defaultValue={b.link?.url || ""} />
        </Columns>
        <SelectField
          id="banner-tone"
          label="Style"
          defaultValue={b.tone || "info"}
          help="A notice is quiet; a warning is amber."
          options={[
            ["info", "Notice"],
            ["warning", "Warning"],
          ]}
        />
        <SwitchRow id="banner-signed-out" label="Show it on the sign-in page" defaultChecked={!!b.signedOut} description="Anyone who opens Chat sees it there, signed in or not." />
        <SwitchRow id="banner-dismissible" label="Let people close it" defaultChecked={!!b.dismissible} description="A closed banner stays closed in that browser until you change its text or link." />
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
