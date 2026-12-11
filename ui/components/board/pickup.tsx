"use client";

// A board's pickup: the control in the board's header that says whether the assistant
// picks up this board's cards on its own (off, on and when next, paused and why, or
// ended with Renew), and the dialog that sets it up. The dialog is built from the
// routine dialog's parts. Endpoints in api/src/routines/pickup.rs.

import { useQueryClient } from "@tanstack/react-query";
import { Forward, Pause, Play, RotateCcw } from "lucide-react";
import { toast } from "sonner";
import { Columns, DangerButton, FormActions, FormDialog, FormError, Pill, SelectField, TextAreaField, messageOf, useConfirm, useSubmit } from "@/components/manage/kit";
import { GRANTS_TEXT, GrantList } from "@/components/routines/grants";
import { LimitFields, ModelField, ScheduleFields, UsesFields, scheduleOf, useUses } from "@/components/routines/routine-dialog";
import {
  MAX_CARDS_PER_SLOT,
  browserZone,
  dayFromToday,
  dayWords,
  pickupKey,
  pickupPath,
  pickupWords,
  refreshRoutines,
  routinePath,
  type Pickup,
  type PickupBody,
  type RoutineDetail,
  type RoutineLimits,
} from "@/components/routines/api";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { cn } from "@/lib/utils";
import { type Card, handCard, refreshBoard } from "./api";

/** What the dialog's form says, as the body the server takes. */
export function pickupBody(form: FormData, off: string[], collectionIds: string[], zone: string): PickupBody {
  return {
    prompt: String(form.get("routine-prompt") || "").trim(),
    model: String(form.get("routine-model") || ""),
    collectionIds,
    connectionsOff: off,
    workspace: form.get("routine-workspace") === "on",
    browser: form.get("routine-browser") === "on",
    schedule: scheduleOf(form),
    timeZone: zone,
    minutes: Number(form.get("routine-minutes") || 10),
    endsOn: String(form.get("routine-ends") || ""),
    cardsPerSlot: Number(form.get("pickup-cards") || 1),
  };
}

/** After a change to the pickup: the board's header, the Routines page and the count read again. */
function useRefresh(projectId: string) {
  const client = useQueryClient();
  return (saved?: Pickup) => {
    if (saved) client.setQueryData(pickupKey(projectId), saved);
    else void client.invalidateQueries({ queryKey: pickupKey(projectId) });
    void refreshRoutines(client);
    refreshBoard(client, projectId);
  };
}

/** The board header's control: the person's pickup for this board, which opens the dialog. */
export function PickupControl({ pickup, onOpen, projectId }: { pickup: Pickup; onOpen: () => void; projectId: string }) {
  const refresh = useRefresh(projectId);
  const r = pickup.routine;
  const state = pickupWords(r, pickup.limits);
  async function renew() {
    if (!r) return;
    try {
      const saved = await api.request<RoutineDetail>(`${routinePath(r.id)}/renew`, { method: "POST" });
      refresh();
      toast(`Pickup renewed until ${dayWords(saved.routine.endsOn)}`);
    } catch (e) {
      toast(messageOf(e));
    }
  }
  return (
    <div className="flex min-w-0 max-w-full items-center gap-2">
      <Button variant="outline" onClick={onOpen} className="min-w-0 max-w-full shrink" aria-label={`Pickup by the assistant: ${state.label}${state.detail ? `. ${state.detail}` : ""}`} title={state.detail || "Let the assistant pick up this board’s cards on its own"}>
        <Forward className="text-muted-foreground" />
        <span>Pickup</span>
        <Pill tone={state.tone}>{state.label}</Pill>
        {state.detail && <span className="min-w-0 truncate font-normal text-muted-foreground">{state.detail}</span>}
      </Button>
      {r?.status === "ended" && (
        <Button variant="outline" onClick={renew}>
          <RotateCcw /> Renew
        </Button>
      )}
    </div>
  );
}

/**
 * Sets up or changes the person's pickup for the board. `then` is a card to hand over
 * once it is saved, when handing it over is what opened the dialog.
 */
export function PickupDialog({
  open,
  onOpenChange,
  projectId,
  pickup,
  then,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  projectId: string;
  pickup: Pickup | undefined;
  then?: Card | null;
}) {
  const refresh = useRefresh(projectId);
  const confirm = useConfirm();
  const r = pickup?.routine ?? null;
  const limits: RoutineLimits = pickup?.limits ?? { minHours: 4, maxDays: 90, defaultDays: 30, maxMinutes: 30, defaultMinutes: 10, perPerson: 10, idleDays: 14, renewDays: 3 };
  const uses = useUses(r);
  const zone = browserZone();
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    const saved = await api.request<Pickup>(pickupPath(projectId), { method: "PUT", body: pickupBody(form, uses.off, uses.picked, zone) });
    refresh(saved);
    onOpenChange(false);
    if (then) {
      try {
        const handed = await handCard(projectId, then.id);
        refresh();
        toast(handed.queued ? "Pickup is on. The card waits for the assistant." : "Pickup is on. The assistant works the card in the background.");
      } catch (e) {
        toast(messageOf(e));
      }
    } else toast(r ? "Pickup saved" : "Pickup is on");
  });
  async function act(what: "pause" | "resume") {
    if (!r) return;
    try {
      await api.request<RoutineDetail>(`${routinePath(r.id)}/${what}`, { method: "POST" });
      refresh();
      toast(what === "pause" ? "Pickup paused. Cards you hand over still run." : "Pickup resumed");
    } catch (e) {
      toast(messageOf(e));
    }
  }
  const turnOff = () =>
    r &&
    confirm.ask({
      title: "Turn off pickup for this board?",
      text: "The assistant stops picking up this board’s cards. Cards waiting for it stay where they are; a card it is working or left in Needs you goes to Up next. Each says why on the card. Its history and what it may do without asking are deleted, and the chats of its runs stay.",
      label: "Turn off pickup",
      action: async () => {
        await api.request(routinePath(r.id), { method: "DELETE" });
        refresh();
        onOpenChange(false);
        toast("Pickup turned off");
      },
    });
  return (
    <>
      {confirm.element}
      <FormDialog
        open={open}
        onOpenChange={onOpenChange}
        wide
        title={r ? "Pickup for this board" : then ? "Hand cards to the assistant" : "Turn on pickup"}
        description="The assistant works this board’s cards on its own, as you, while you are away: the cards you hand to it, and on its schedule the top cards of Up next that a person put there. It works one card at a time, each in a chat of its own in this project, and leaves the card done or in Needs you."
      >
        {/* Its fields keep what was typed until the dialog closes; a new routine opens them again. */}
        <form key={r?.id ?? "new"} onSubmit={onSubmit} className="grid gap-4">
          <TextAreaField
            id="routine-prompt"
            label="What the assistant should know"
            maxLength={8000}
            rows={4}
            defaultValue={r?.prompt ?? ""}
            placeholder="Figures go in figures/ as PDF. Ask before submitting anything to the gpu partition."
            help="Read with every card it works on this board. Optional."
          />
          <div className="grid gap-1.5">
            <span className="text-md font-medium">Picks up from Up next</span>
            <span className="text-xs text-muted-foreground">Each time, it takes the top cards of Up next that nobody is on and that a person put there, never ones the assistant added on its own.</span>
          </div>
          <ScheduleFields schedule={r?.schedule} limits={limits} />
          <Columns>
            <SelectField
              id="pickup-cards"
              label="Cards each time"
              options={Array.from({ length: MAX_CARDS_PER_SLOT }, (_, i) => [String(i + 1), i === 0 ? "1 card" : `${i + 1} cards`] as const)}
              defaultValue={String(r?.cardsPerSlot ?? 1)}
              help="Worked one after the other."
            />
            <ModelField value={r?.model} />
          </Columns>
          <UsesFields open={open} routine={r} uses={uses} />
          <LimitFields routine={r?.status === "ended" ? { ...r, endsOn: dayFromToday(limits.defaultDays) } : r} limits={limits} />
          <fieldset className="grid gap-1.5 rounded-md border p-3">
            <legend className="px-1 text-md font-medium">May do without asking</legend>
            <p className="text-xs text-muted-foreground">{GRANTS_TEXT}</p>
            {r ? <GrantList routineId={r.id} grants={pickup?.grants ?? []} onChanged={() => refresh()} /> : <p className="text-sm text-muted-foreground">Nothing yet. When a run stops for your say, choose Allow for this routine.</p>}
          </fieldset>
          <FormError message={error} />
          <div className={cn("flex flex-wrap items-center gap-2", r ? "justify-between" : "justify-end")}>
            {r && (
              <div className="flex flex-wrap gap-2">
                {r.status === "on" && (
                  <Button type="button" variant="outline" onClick={() => act("pause")}>
                    <Pause /> Pause
                  </Button>
                )}
                {r.status === "paused" && (
                  <Button type="button" variant="outline" onClick={() => act("resume")}>
                    <Play /> Resume
                  </Button>
                )}
                <DangerButton size="default" type="button" onClick={turnOff}>
                  Turn off
                </DangerButton>
              </div>
            )}
            <FormActions>
              <Button type="submit" disabled={busy}>
                {r ? (r.status === "ended" ? "Save and run again" : "Save") : then ? "Turn on and hand over" : "Turn on pickup"}
              </Button>
            </FormActions>
          </div>
        </form>
      </FormDialog>
    </>
  );
}
