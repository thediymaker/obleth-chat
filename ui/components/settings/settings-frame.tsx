"use client";

// The frame of every settings page. The pages are listed in the settings menu, in
// the app sidebar's place; on a phone, where that is a drawer, each page starts
// with a button that names it and opens the menu.

import { ChevronDown } from "lucide-react";
import { usePathname } from "next/navigation";
import { Page } from "@/components/app-shell/page";
import { Button } from "@/components/ui/button";
import { pageName } from "./settings-index";
import { OPEN_NAVIGATION_EVENT, useViewer } from "./settings-menu";

export function SettingsFrame({ children }: { children: React.ReactNode }) {
  const name = pageName(usePathname(), useViewer());
  return (
    <Page>
      <Button variant="outline" className="mb-4 min-[761px]:hidden" aria-haspopup="dialog" onClick={() => window.dispatchEvent(new Event(OPEN_NAVIGATION_EVENT))}>
        {name ? `Settings: ${name}` : "Settings"}
        <ChevronDown />
      </Button>
      {children}
    </Page>
  );
}
