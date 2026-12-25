// What the settings menu lists, and what "Find a setting" searches: the menu's
// pages, the cards of the Personal page and the items of System, each with a few
// plain words people may look for instead of its name.

import { Box, ChartColumn, ChartNoAxesCombined, Clock, Gauge, KeyRound, LayoutGrid, Link2, Palette, Server, Terminal, ThumbsUp, User, Users } from "lucide-react";

type Icon = React.ComponentType<{ className?: string }>;

/** Who may open something: administrators only, or only with these server features on. */
interface Needs {
  admin?: boolean;
  feature?: string;
}

export interface MenuPage extends Needs {
  href: string;
  label: string;
  icon: Icon;
  words: string;
}
export interface MenuGroup {
  label: string;
  admin?: boolean;
  pages: MenuPage[];
}

const adminPage = (section: string, label: string, icon: Icon, words: string) => ({ href: `/settings/admin/${section}`, section, label, icon, words, admin: true as const });

const PEOPLE = [adminPage("users", "People", Users, "accounts users invite password role sign-in"), adminPage("groups", "Groups", LayoutGrid, "teams members sharing")] as const;
const USE = [
  adminPage("usage", "Usage & limits", ChartNoAxesCombined, "tokens requests quota statistics spend"),
  adminPage("insights", "Insights", Gauge, "topics kinds of use research analytics titles"),
  adminPage("feedback", "Feedback", ThumbsUp, "ratings thumbs comments reports"),
  adminPage("audit", "Activity", Clock, "audit log history security events changes"),
] as const;
const SERVER = [
  adminPage("models", "Models", Box, "publish default llm short list provider"),
  adminPage("workspaces", "Workspaces", Terminal, "pods kubernetes sandboxes browser containers"),
  adminPage("appearance", "Branding", Palette, "logo name colors theme appearance site"),
  adminPage("system", "System", Server, "server configuration version setup"),
] as const;

/** The Administration sections, one address each: /settings/admin/<section>. */
export const ADMIN_SECTIONS = [...PEOPLE, ...USE, ...SERVER];
export type AdminSection = "users" | "groups" | "usage" | "insights" | "feedback" | "audit" | "models" | "workspaces" | "appearance" | "system";

export const MENU: MenuGroup[] = [
  {
    label: "You",
    pages: [
      { href: "/settings", label: "Personal", icon: User, words: "profile account preferences" },
      { href: "/settings/usage", label: "Usage", icon: ChartColumn, words: "tokens requests limits statistics today" },
      { href: "/settings/mcp", label: "Connections", icon: Link2, words: "mcp servers tools github globus integrations", feature: "connections" },
      { href: "/settings/secrets", label: "Secrets", icon: KeyRound, words: "passwords keys credentials", feature: "connections" },
    ],
  },
  { label: "People", admin: true, pages: [...PEOPLE] },
  { label: "Use", admin: true, pages: [...USE] },
  { label: "Server", admin: true, pages: [...SERVER] },
];

export interface Viewer {
  admin: boolean;
  features: Record<string, boolean | undefined>;
}
export const allowed = (item: Needs, viewer: Viewer) => (!item.admin || viewer.admin) && (!item.feature || !!viewer.features[item.feature]);

/** The menu page an address is on: a group's page is under Groups, and an unknown
 *  Administration section opens People. */
export function menuHref(path: string): string {
  const [, first, second, third = ""] = path.split("/");
  if (first !== "settings") return "";
  if (second !== "admin") return second ? `/settings/${second}` : "/settings";
  return `/settings/admin/${ADMIN_SECTIONS.some((s) => s.section === third) ? third : "users"}`;
}

/** The open page's name in the menu; "" for an address the menu does not offer this person. */
export function pageName(path: string, viewer: Viewer): string {
  const href = menuHref(path);
  return MENU.flatMap((g) => g.pages).find((p) => p.href === href && allowed(p, viewer))?.label ?? "";
}

export interface Setting extends Needs {
  label: string;
  href: string;
  /** Where it is, shown beside the result. */
  where: string;
  words: string;
}

const card = (id: string, label: string, words: string, feature?: string): Setting => ({ label, href: `/settings?show=${id}`, where: "Personal", words, feature });
const system = (id: string, label: string, words: string, feature?: string): Setting => ({ label, href: `/settings/admin/system?show=${id}`, where: "System", words, admin: true, feature });

export const SETTINGS: Setting[] = [
  ...MENU.flatMap((g) => g.pages.map((p) => ({ label: p.label, href: p.href, where: g.admin ? "Administration" : "You", words: p.words, admin: p.admin, feature: p.feature }))),
  card("profile", "Profile", "display name username"),
  card("defaults", "Chat defaults", "default model temperature instructions generation reasoning"),
  card("agent", "Workspace agent", "instructions coding", "workspaces"),
  card("presets", "Saved presets", "preset templates combinations"),
  card("browser", "Browser", "web cookies signed-in sites", "browser"),
  card("log", "Project log", "diary daily entry journal", "log"),
  card("security", "Security", "password sessions sign out devices"),
  card("access", "API access", "tokens api keys mcp claude code"),
  card("appearance", "Appearance", "theme dark light accent compact spacing focus mode layout"),
  card("files", "Your files", "attachments uploads documents images storage"),
  card("favorites", "Favorite models", "pin favourites chooser"),
  system("about", "About", "version release database migration replica images"),
  system("banner", "Banner", "announcement notice message warning"),
  system("retention", "Data retention", "retention delete cleanup expire keep"),
  system("sign-ins", "Sign-ins", "sessions unused idle inactive devices sign out"),
  system("github", "GitHub", "git repositories app connect", "connections"),
  system("globus", "Globus", "data transfer storage connect", "connections"),
  system("search", "Knowledge search", "embedding index reindex vectors rag", "knowledge"),
  system("source", "Source check", "citations verify sources"),
  system("decisions", "Decisions", "classifier auto routing checks"),
  system("memory", "Memory", "remember facts"),
  system("routines", "Routines", "schedule scheduled recurring automation"),
  system("log", "Project log", "diary daily entry journal"),
  system("notebook", "Notebook guides", "notebook study guide briefing", "knowledge"),
  system("compare", "Comparing answers", "compare side by side two models"),
];

/** The settings this person can open that hold every word typed: names first, then whole
 *  synonyms ("password" is under Security, before the "passwords" of Secrets), and a
 *  person's own settings before the server's. */
export function findSettings(query: string, viewer: Viewer): Setting[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  const has = (text: string) => words.every((w) => text.toLowerCase().includes(w));
  const whole = (s: Setting) => words.every((w) => s.words.toLowerCase().split(" ").includes(w));
  const rank = (s: Setting) => (has(s.label) ? 0 : whole(s) ? 2 : 4) + (s.admin ? 1 : 0);
  return SETTINGS.filter((s) => allowed(s, viewer) && has(`${s.label} ${s.where} ${s.words}`)).sort((a, b) => rank(a) - rank(b));
}
