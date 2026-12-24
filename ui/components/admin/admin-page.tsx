"use client";

// Settings › Administration: accounts, model access, and service activity, one page
// per section. The URL keeps the earlier hashes' shape: /settings/admin/<section>,
// and /settings/admin/groups/<id> for one group. Only administrators see any of it,
// and nobody else's browser asks for administrator data.

import { Shield } from "lucide-react";
import Link from "next/link";
import { usePageChrome } from "@/components/app-shell/chrome";
import { EmptyState } from "@/components/app-shell/page";
import { ADMIN_SECTIONS, type AdminSection } from "@/components/settings/settings-index";
import { SettingsHeader } from "@/components/settings/settings-header";
import { Button } from "@/components/ui/button";
import { useSession } from "@/lib/session";
import { ActivityTab } from "./activity-tab";
import { AppearanceTab } from "./appearance-tab";
import { FeedbackTab } from "./feedback-tab";
import { GroupsTab } from "./groups-tab";
import { InsightsTab } from "./insights-tab";
import { ModelsTab } from "./models-tab";
import { PeopleTab } from "./people-tab";
import { SystemTab } from "./system-tab";
import { UsageTab } from "./usage-tab";
import { WorkspacesTab } from "./workspaces-tab";

export type { AdminSection };

/** The line under each section's heading. Usage, Workspaces and System draw their own
 *  heading, with their controls in it. */
const DESCRIPTIONS: Partial<Record<AdminSection, string>> = {
  users: "Accounts on this server and how each one signs in.",
  groups: "Members share projects and collections with their group, and a model can be limited to certain groups. Groups do not grant administrator access.",
  models: "Publish models, choose the default, and control generation settings. Provider endpoints and credentials are managed in Obleth Gateway.",
  insights: "What kinds of work people use Chat for.",
  feedback: "How people rated the replies they got.",
  audit: "Administrative changes and account security events. Chat content stays private.",
  appearance: "The name, logo and look of this site.",
};

/** Which section and group a path names, as adminLocation read the hash. Unknown sections open People. */
export function adminLocation(segments: string[] = []): { section: AdminSection; groupId: string } {
  const [first = "users", second = ""] = segments.map((s) => decodeURIComponent(s));
  const section = ADMIN_SECTIONS.find((s) => s.section === first)?.section as AdminSection | undefined;
  return { section: section ?? "users", groupId: section === "groups" ? second : "" };
}

export function AdminPage({ segments = [] }: { segments?: string[] }) {
  const { isAdmin } = useSession();
  const { section, groupId } = adminLocation(segments);
  const title = ADMIN_SECTIONS.find((s) => s.section === section)?.label ?? "Administration";
  usePageChrome(isAdmin ? `Administration › ${title}` : "Administration");
  if (!isAdmin)
    return (
      <div className="min-w-0">
        <SettingsHeader title="Administration" />
        <EmptyState
          icon={Shield}
          title="Administrator access required"
          text="Your personal account settings are available below."
          action={
            <Button variant="outline" asChild>
              <Link href="/settings">Open Settings</Link>
            </Button>
          }
        />
      </div>
    );
  const description = DESCRIPTIONS[section];
  return (
    <div className="min-w-0">
      {description && <SettingsHeader title={title} description={description} />}
      {section === "users" && <PeopleTab />}
      {section === "groups" && <GroupsTab groupId={groupId} />}
      {section === "models" && <ModelsTab />}
      {section === "usage" && <UsageTab />}
      {section === "insights" && <InsightsTab />}
      {section === "workspaces" && <WorkspacesTab />}
      {section === "feedback" && <FeedbackTab />}
      {section === "audit" && <ActivityTab />}
      {section === "appearance" && <AppearanceTab />}
      {section === "system" && <SystemTab />}
    </div>
  );
}
