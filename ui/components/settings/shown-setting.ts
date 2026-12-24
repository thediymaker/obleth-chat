"use client";

import { useSearchParams } from "next/navigation";
import { useEffect, useRef } from "react";

const AGAIN = "obleth:show-setting";
/** The link of a found setting was pressed. When its page is already open on it, the
 *  address does not change, so the page is asked to show it again. */
export function showAgain(href: string) {
  if (`${window.location.pathname}${window.location.search}` === href) window.dispatchEvent(new Event(AGAIN));
}

/** Runs `show` when the link of the setting that is already open is pressed again. */
export function useShowAgain(show: () => void) {
  const run = useRef(show);
  useEffect(() => {
    run.current = show;
  });
  useEffect(() => {
    const again = () => run.current();
    window.addEventListener(AGAIN, again);
    return () => window.removeEventListener(AGAIN, again);
  }, []);
}

/** Brings the setting an address names (?show=<id>) into view once the page is `ready`.
 *  It does so once: a page that loads something again later leaves the focus alone.
 *  `heading` finds its heading, or nothing for a setting that is somewhere else. */
export function useShownSetting(ready: boolean, heading: (id: string) => HTMLElement | null | undefined) {
  const id = useSearchParams().get("show");
  const shown = useRef<string | null>(null);
  const show = () => {
    const element = ready && id ? heading(id) : null;
    if (!element) return;
    shown.current = id;
    element.tabIndex = -1;
    const card = element.closest("section") ?? element;
    card.style.scrollMarginTop = "1rem";
    card.scrollIntoView({ block: "start" });
    element.focus({ preventScroll: true });
  };
  const latest = useRef(show);
  useEffect(() => {
    latest.current = show;
  });
  useEffect(() => {
    if (!id) shown.current = null;
    else if (ready && shown.current !== id) latest.current();
  }, [ready, id]);
  useShowAgain(show);
}
