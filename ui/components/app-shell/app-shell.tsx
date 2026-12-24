"use client";

import { PanelLeft, Search } from "lucide-react";
import { usePathname, useRouter } from "next/navigation";
import { useEffect, useState } from "react";
import { ChromeProvider, useChrome } from "@/components/app-shell/chrome";
import { FeedbackDialog } from "@/components/app-shell/feedback-dialog";
import { Sidebar } from "@/components/app-shell/sidebar";
import { ChatDialogs } from "@/components/chat/chat-dialogs";
import { NEW_CHAT_EVENT, OPEN_SEARCH_EVENT } from "@/components/chat/chat-provider";
import { SearchDialog } from "@/components/chat/search-dialog";
import { OPEN_NAVIGATION_EVENT } from "@/components/settings/settings-menu";
import { rememberChatPage } from "@/lib/chat-page";
import { StatusBar } from "@/components/chat/status-bar";
import { FocusToggle } from "@/components/chat/focus-toggle";
import { ScratchPad } from "@/components/scratch/scratch-pad";
import { SiteBanner } from "@/components/site-banner";
import { ThemeToggle } from "@/components/theme-toggle";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { usePreferences } from "@/lib/queries";
import { OPEN_EVENT as OPEN_SCRATCH_EVENT, isShortcut as isScratchShortcut } from "@/lib/scratch";
import { useSession } from "@/lib/session";
import { cn } from "@/lib/utils";

/** The signed-in frame: sidebar, top bar and the page. */
export function AppShell({ children }: { children: React.ReactNode }) {
  return (
    <ChromeProvider>
      <Frame>{children}</Frame>
    </ChromeProvider>
  );
}

function Frame({ children }: { children: React.ReactNode }) {
  const [drawer, setDrawer] = useState(false);
  const [search, setSearch] = useState(false);
  const [feedback, setFeedback] = useState(false);
  const [scratch, setScratch] = useState(false);
  const router = useRouter();
  const path = usePathname();
  const { title, actions, crumb } = useChrome();
  const { banner } = useSession();
  // Settings' layout choices: focus mode hides the navigation, compact spacing fits more.
  const preferences = (usePreferences().data as { preferences?: { focus?: boolean; density?: string } } | undefined)?.preferences;
  const focus = !!preferences?.focus;
  const density = preferences?.density === "compact" ? "compact" : "comfortable";

  // In Settings the sidebar is the settings menu, the only way between those pages,
  // so focus mode does not hide it there.
  const inSettings = path === "/settings" || path.startsWith("/settings/");
  const hideSidebar = focus && !inSettings;

  // A new page starts at the top, and the mobile drawer closes.
  useEffect(() => {
    setDrawer(false);
    rememberChatPage(path);
  }, [path]);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const mod = event.metaKey || event.ctrlKey;
      if (mod && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setSearch((open) => !open);
      } else if (mod && event.shiftKey && event.key.toLowerCase() === "o") {
        event.preventDefault();
        window.dispatchEvent(new Event(NEW_CHAT_EVENT));
        router.push("/");
      } else if (isScratchShortcut(event)) {
        event.preventDefault();
        setScratch((open) => !open);
      }
    }
    const openSearch = () => setSearch(true);
    const openScratch = () => setScratch(true);
    const openNavigation = () => setDrawer(true);
    window.addEventListener("keydown", onKey);
    window.addEventListener(OPEN_NAVIGATION_EVENT, openNavigation);
    window.addEventListener(OPEN_SEARCH_EVENT, openSearch);
    window.addEventListener(OPEN_SCRATCH_EVENT, openScratch);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener(OPEN_NAVIGATION_EVENT, openNavigation);
      window.removeEventListener(OPEN_SEARCH_EVENT, openSearch);
      window.removeEventListener(OPEN_SCRATCH_EVENT, openScratch);
    };
  }, [router]);

  return (
    <div className="relative flex h-dvh overflow-hidden" data-density={density} data-focus={focus || undefined}>
      <a href="#main" className="fixed -top-16 left-2.5 z-50 rounded-md bg-foreground p-3 text-background focus:top-2.5">
        Skip to content
      </a>
      <div className={cn("hidden", !hideSidebar && "min-[761px]:flex")}>
        <Sidebar onSearch={() => setSearch(true)} onFeedback={() => setFeedback(true)} />
      </div>
      <Sheet open={drawer} onOpenChange={setDrawer}>
        <SheetContent
          side="left"
          className="w-56 p-0"
          // Escape in a filled field (Find a setting) clears the field, not the drawer.
          onEscapeKeyDown={(event) => {
            if (event.target instanceof HTMLInputElement && event.target.value) event.preventDefault();
          }}
        >
          <SheetTitle className="sr-only">Navigation</SheetTitle>
          <Sidebar onNavigate={() => setDrawer(false)} onSearch={() => setSearch(true)} onFeedback={() => setFeedback(true)} />
        </SheetContent>
      </Sheet>
      <div className="flex min-w-0 flex-1 flex-col">
        <header className="flex h-14 shrink-0 items-center gap-4 border-b px-6 leading-[normal] max-[760px]:h-[52px] max-[760px]:gap-2 max-[760px]:px-3">
          <Button variant="ghost" size="icon-sm" className={cn(!hideSidebar && "min-[761px]:hidden")} aria-label="Open navigation" onClick={() => setDrawer(true)}>
            <PanelLeft />
          </Button>
          <div className="flex min-w-0 items-center gap-2.5 text-base font-medium max-[760px]:gap-1.5">
            <span className="font-normal text-muted-foreground max-[760px]:hidden">Personal workspace</span>
            <span className="font-normal text-control-border max-[760px]:hidden">/</span>
            <span className="truncate">{crumb || title}</span>
          </div>
          <div className="mx-auto hidden min-w-0 lg:block">
            <SiteBanner banner={banner} />
          </div>
          <div className="ml-auto flex items-center gap-2">
            <ThemeToggle className="hidden sm:inline-flex" />
            <Button variant="ghost" size="icon-sm" aria-label="Search chats" title="Search chats (⌘K)" onClick={() => setSearch(true)}>
              <Search />
            </Button>
            <ScratchPad open={scratch} onOpenChange={setScratch} />
            {/* A page's own action (a chat's Details), or Focus mode. */}
            {actions ?? <FocusToggle />}
          </div>
        </header>
        {/* relative: hidden form inputs (Radix checkboxes, sr-only labels) position against
            the nearest positioned box; without one they stretch the document below the shell. */}
        <main id="main" tabIndex={-1} className="relative min-h-0 flex-1 overflow-y-auto outline-none">
          {children}
        </main>
        <StatusBar />
      </div>
      <SearchDialog open={search} onOpenChange={setSearch} />
      <FeedbackDialog open={feedback} onOpenChange={setFeedback} />
      <ChatDialogs />
    </div>
  );
}
