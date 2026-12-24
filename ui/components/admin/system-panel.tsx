"use client";

// The holder of one item's form on Administration › System. It stays mounted while
// another item is looked at, so typed changes survive, and it knows whether a form in
// it differs from what it showed when it appeared, which is what is saved.

import { useEffect, useMemo, useRef, useState } from "react";
import { UnsavedContext } from "@/components/manage/kit";

const read = (form: HTMLFormElement) => JSON.stringify([...new FormData(form)]);

export function SystemPanel({
  id,
  hidden,
  onUnsaved,
  onUndo,
  children,
}: {
  id: string;
  hidden: boolean;
  onUnsaved: (id: string, unsaved: boolean) => void;
  onUndo: (id: string) => void;
  children: React.ReactNode;
}) {
  const root = useRef<HTMLDivElement>(null);
  const [unsaved, setUnsaved] = useState(false);

  useEffect(() => {
    const element = root.current!;
    // Each form is compared with what it held when it was first seen: a form that is
    // saved or undone is replaced by a new one.
    const first = new WeakMap<HTMLFormElement, string>();
    const check = () => {
      let differs = false;
      element.querySelectorAll("form").forEach((form) => {
        const now = read(form);
        if (!first.has(form)) first.set(form, now);
        else if (first.get(form) !== now) differs = true;
      });
      setUnsaved(differs);
      onUnsaved(id, differs);
    };
    let timer: ReturnType<typeof setTimeout>;
    const changed = () => {
      check();
      clearTimeout(timer);
      timer = setTimeout(check, 0);
    };
    check();
    // Switches and dropdowns change their hidden inputs without an input event.
    const observer = new MutationObserver(changed);
    observer.observe(element, { subtree: true, childList: true, attributes: true });
    element.addEventListener("input", changed);
    element.addEventListener("change", changed);
    return () => {
      clearTimeout(timer);
      observer.disconnect();
      element.removeEventListener("input", changed);
      element.removeEventListener("change", changed);
    };
  }, [id, onUnsaved]);

  const value = useMemo(() => ({ unsaved, undo: () => onUndo(id) }), [unsaved, onUndo, id]);
  return (
    <div ref={root} data-panel={id} hidden={hidden}>
      <UnsavedContext.Provider value={value}>{children}</UnsavedContext.Provider>
    </div>
  );
}
