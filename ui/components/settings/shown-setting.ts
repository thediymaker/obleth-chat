"use client";

import { useSearchParams } from "next/navigation";
import { useEffect, useRef } from "react";

const AGAIN = "obleth:show-setting";
/** The link of a found setting was pressed. When its page is already open on it, the
 *  address does not change, so the page is asked to show it again. */
export function showAgain(href: string) {
  if (`${window.location.pathname}${window.location.search}` === href) window.dispatchEvent(new Event(AGAIN));
}

/** Brings the setting an address names (?show=<id>) into view once the page is `ready`.
 *  `heading` finds its heading, or nothing for a setting that is somewhere else. */
export function useShownSetting(ready: boolean, heading: (id: string) => HTMLElement | null | undefined) {
  const id = useSearchParams().get("show");
  const find = useRef(heading);
  useEffect(() => {
    find.current = heading;
  });
  useEffect(() => {
    if (!ready || !id) return;
    const show = () => {
      const element = find.current(id);
      if (!element) return;
      element.tabIndex = -1;
      const card = element.closest("section") ?? element;
      card.style.scrollMarginTop = "1rem";
      card.scrollIntoView({ block: "start" });
      element.focus({ preventScroll: true });
    };
    show();
    window.addEventListener(AGAIN, show);
    return () => window.removeEventListener(AGAIN, show);
  }, [ready, id]);
}
