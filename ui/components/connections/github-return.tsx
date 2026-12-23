"use client";

// Coming back from GitHub: the page Chat sends the person back to carries
// `?github=connected` (or app, installed, cancelled, expired, failed). Say how it went
// once, and take the word off the address so a reload does not say it again.

import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { toast } from "sonner";
import { githubKey, githubReturnMessage } from "@/lib/code/github";

export function GithubReturn() {
  const queries = useQueryClient();
  useEffect(() => {
    const url = new URL(window.location.href);
    const message = githubReturnMessage(url.searchParams.get("github"));
    if (!message) return;
    for (const key of ["github", "installation_id", "setup_action"]) url.searchParams.delete(key);
    window.history.replaceState(window.history.state, "", `${url.pathname}${url.search}${url.hash}`);
    void queries.invalidateQueries({ queryKey: githubKey });
    toast(message);
  }, [queries]);
  return null;
}
