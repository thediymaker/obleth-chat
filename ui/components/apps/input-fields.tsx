"use client";

// A field per input of an app, for its Try panel and its page.

import { Field as FormField } from "@/components/manage/kit";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { type Field, isPlace } from "./model";
import { PlaceInput } from "./place-field";
import type { InputValues } from "./step-draft";

/** An input's name as a label: "sample_id" reads "Sample id". */
export const inputLabel = (name: string) => {
  const words = name.replaceAll("_", " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
};

/** `names` shows each input by its own name, as steps and calls use it. */
export function InputFields({ inputs, values, onChange, names = false, prefix }: { inputs: Field[]; values: InputValues; onChange: (name: string, value: InputValues[string]) => void; names?: boolean; prefix: string }) {
  return inputs.map((f) => {
    const id = `${prefix}-${f.name}`;
    const value = values[f.name];
    const text = typeof value === "string" ? value : "";
    const label = `${names ? f.name : inputLabel(f.name)}${f.required ? "" : " (optional)"}`;
    if (f.type === "boolean")
      return (
        <label key={f.name} htmlFor={id} className="flex items-start gap-2.5 text-md">
          <Checkbox id={id} checked={!!value} onCheckedChange={(v) => onChange(f.name, !!v)} className="mt-0.5" />
          <span>
            <strong className="font-medium">{names ? f.name : inputLabel(f.name)}</strong>
            {f.description && <span className="block text-xs text-muted-foreground">{f.description}</span>}
          </span>
        </label>
      );
    return (
      <FormField key={f.name} id={id} label={label} help={f.description || undefined}>
        {f.type === "file" || f.type === "folder" ? (
          <PlaceInput id={id} kind={f.type} value={isPlace(value) ? value : undefined} onChange={(place) => onChange(f.name, place)} />
        ) : f.type === "json" ? (
          <Textarea id={id} rows={3} className="font-mono text-sm" placeholder='["a", "b"]' value={text} onChange={(e) => onChange(f.name, e.target.value)} />
        ) : (
          <Input id={id} type={f.type === "number" ? "number" : "text"} step={f.type === "number" ? "any" : undefined} value={text} onChange={(e) => onChange(f.name, e.target.value)} />
        )}
      </FormField>
    );
  });
}
