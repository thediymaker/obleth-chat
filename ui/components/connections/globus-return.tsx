"use client";

// Coming back from Globus: the page Chat sends the person back to carries
// `?globus=connected` (or cancelled, expired, failed). Say how it went once, and
// take the word off the address so a reload does not say it again.

import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { toast } from "sonner";
import { returnMessage } from "@/lib/chat/transfer-card";

export function GlobusReturn() {
  const queries = useQueryClient();
  useEffect(() => {
    const url = new URL(window.location.href);
    const message = returnMessage(url.searchParams.get("globus"));
    if (!message) return;
    url.searchParams.delete("globus");
    window.history.replaceState(window.history.state, "", `${url.pathname}${url.search}${url.hash}`);
    void queries.invalidateQueries({ queryKey: ["globus"] });
    toast(message);
  }, [queries]);
  return null;
}
