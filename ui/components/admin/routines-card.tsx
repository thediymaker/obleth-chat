"use client";

// Administration › System › Routines: whether people may have prompts Chat runs for
// them on a schedule, and the limits that stop routines of people who no longer use
// Chat from running on. Endpoint in api/src/routines/mod.rs.

import { toast } from "sonner";
import { Dropdown, FieldRow, FormError, Note, NumberRow, SaveRow, Section, SwitchRow, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";

export interface RoutineSettings {
  enabled: boolean;
  minHours: number;
  maxDays: number;
  idleDays: number;
  perPerson: number;
  maxMinutes: number;
  atOnce: number;
  routines: number;
  people: number;
  on: number;
  runsThisWeek: number;
  gateway: boolean;
  error?: string;
}

// 24 hours is longer than any gap a routine every few hours may have (1 to 12), so it
// offers none of them.
const GAPS = [1, 2, 3, 4, 6, 8, 12, 24].map((h) => [String(h), h === 24 ? "Not offered" : h === 1 ? "1 hour" : `${h} hours`] as const);

/** What the form says, as the body the server takes. */
export function routinesBody(form: FormData) {
  const n = (name: string) => Number(form.get(name));
  return {
    enabled: form.get("routines-enabled") === "on",
    minHours: n("routines-min-hours"),
    maxDays: n("routines-max-days"),
    idleDays: n("routines-idle-days"),
    perPerson: n("routines-per-person"),
    maxMinutes: n("routines-max-minutes"),
    atOnce: n("routines-at-once"),
  };
}

export function RoutinesCard({ routines: r, onSaved }: { routines: RoutineSettings; onSaved: (r: RoutineSettings) => void }) {
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    onSaved(await api.request<RoutineSettings>("/api/admin/routines", { method: "PUT", body: routinesBody(form) }));
    toast("Routines saved");
  });
  return (
    <Section
      title="Routines"
      description="People can have Chat run a message for them on a schedule while they are away, such as checking their jobs every weekday at 8:00. Each run is a chat Chat starts as them, charged to them like any other. Their routines stop at an end date they renew, and pause when they stop using Chat."
    >
      <form onSubmit={onSubmit} className="grid gap-3">
        <SwitchRow id="routines-enabled" label="Turn on routines" defaultChecked={r.enabled} disabled={!r.gateway} description={r.gateway ? "Off, nothing runs and the Routines page is hidden. Routines people made stay for when it is back on." : "Routines ask models through the gateway; connect one first."} />
        <FieldRow id="routines-min-hours" label="Shortest gap" help="For routines that run every few hours. Not offered leaves people daily and weekly routines only. Routines already made keep their schedule until their end date.">
          <Dropdown id="routines-min-hours" name="routines-min-hours" defaultValue={String(r.minHours)} aria-describedby="routines-min-hours-help" className="w-32">
            {GAPS.map(([value, name]) => (
              <option key={value} value={value}>
                {name}
              </option>
            ))}
          </Dropdown>
        </FieldRow>
        <NumberRow id="routines-per-person" label="Routines per person" min={1} max={100} required defaultValue={r.perPerson} />
        <NumberRow id="routines-max-days" label="Longest end date" unit="days" min={1} max={365} required defaultValue={r.maxDays} help="From when a routine is made or renewed. New ones end after 30 days, or this, if shorter." />
        <NumberRow id="routines-idle-days" label="Pause after unused for" unit="days" min={1} max={365} required defaultValue={r.idleDays} help="Without opening Chat or sending a message. The person resumes them." />
        <NumberRow id="routines-max-minutes" label="Longest run" unit="minutes" min={1} max={240} required defaultValue={r.maxMinutes} help="Each person picks up to this; 10 by default." />
        <NumberRow id="routines-at-once" label="Runs at once" min={1} max={64} required defaultValue={r.atOnce} help="On each replica. More wait a minute for the next turn." />
        <Note>
          {r.routines} {r.routines === 1 ? "routine" : "routines"} for {r.people} {r.people === 1 ? "person" : "people"}, {r.on} on. {r.runsThisWeek} {r.runsThisWeek === 1 ? "run" : "runs"} in the last 7 days.
        </Note>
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
