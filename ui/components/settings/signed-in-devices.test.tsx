import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { byBrowser, isIdle, SignedInDevices, type DeviceSession } from "./signed-in-devices";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));

const CHROME = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";
const FIREFOX = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
const SAFARI = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile/15E148 Safari/604.1";
const ago = (days: number) => new Date(Date.now() - days * 86_400_000).toISOString();
const one = (id: string, userAgent: string, made: number, used: number | null = made, current = false): DeviceSession => ({ id, userAgent, current, createdAt: ago(made), expiresAt: ago(made - 90), lastUsedAt: used === null ? null : ago(used) });

/** 24 sign-ins as a long session length leaves them: 18 in Chrome, 4 in Firefox, one on a phone, and this one. */
const many = [
  one("me", CHROME, 0, 0, true),
  ...Array.from({ length: 18 }, (_, i) => one(`c${i}`, CHROME, i * 4 + 1)),
  ...Array.from({ length: 4 }, (_, i) => one(`f${i}`, FIREFOX, i * 10 + 2, i * 10 + 2)),
  one("p", SAFARI, 60, 0.1),
];
function show(sessions = many, since?: string) {
  const calls = mockApi(() => ({}));
  const onRefresh = vi.fn();
  renderPage(<SignedInDevices sessions={sessions} since={since} loading={false} error={null} onRefresh={onRefresh} />);
  return { calls, onRefresh };
}
const list = () => screen.getByRole("list", { name: "Signed-in devices" });
const confirm = async () => userEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Sign out" }));

test("many sign-ins are one row a browser, this device first and then the one used last", async () => {
  const { calls, onRefresh } = show();
  expect(within(list()).getAllByRole("heading").map((h) => h.textContent)).toEqual(["Chrome on Windows This device", "Safari on iOS", "Chrome on Windows", "Firefox on Linux"]);
  expect(within(list()).getByText("18 sign-ins · last used yesterday")).toBeInTheDocument();
  expect(within(list()).getByText(/^Last used 2 h ago · signed in /)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Show the sign-ins of Firefox on Linux" }));
  const single = within(screen.getByRole("list", { name: "Sign-ins of Firefox on Linux" })).getAllByRole("listitem");
  expect(single).toHaveLength(4);
  await userEvent.click(within(single[1]!).getByRole("button"));
  // One of several is named by its date.
  expect(await screen.findByRole("heading", { name: /^Sign out the Firefox on Linux sign-in from .+\?$/ })).toBeInTheDocument();
  await confirm();
  await waitFor(() => expect(calls).toContainEqual({ path: "/api/auth/sessions/revoke", method: "POST", body: { ids: ["f1"] } }));
  expect(onRefresh).toHaveBeenCalled();
  await waitFor(() => expect(screen.getByRole("heading", { name: "Signed-in devices" })).toHaveFocus());
});

test("a browser's sign-ins end together, and so do the ones not used for 30 days", async () => {
  const { calls } = show();
  await userEvent.click(screen.getByRole("button", { name: "Sign out all 4 of Firefox on Linux" }));
  expect(calls).toHaveLength(0);
  await confirm();
  await waitFor(() => expect(calls).toContainEqual({ path: "/api/auth/sessions/revoke", method: "POST", body: { ids: ["f0", "f1", "f2", "f3"] } }));
  const idle = many.filter((s) => isIdle(s)).map((s) => s.id);
  expect(idle).toHaveLength(11);
  await userEvent.click(screen.getByRole("button", { name: "Sign out 11 not used for 30 days" }));
  await confirm();
  await waitFor(() => expect(calls.at(-1)?.body).toEqual({ ids: expect.arrayContaining(idle) }));
  await userEvent.click(screen.getByRole("button", { name: "Sign out other devices" }));
  await confirm();
  await waitFor(() => expect(calls.at(-1)).toEqual({ path: "/api/auth/sessions/revoke-others", method: "POST", body: undefined }));
});

test("without a last use it says when it was signed in, and calls nothing unused", () => {
  show([one("me", CHROME, 0, 0, true), one("a", FIREFOX, 80, null)]);
  expect(within(list()).getByText(/^Signed in /, { selector: "li:last-child p" })).toBeInTheDocument();
  expect(screen.queryByText(/not used for/)).toBeNull();
  expect(screen.queryByText(/Every sign-in stays here/)).toBeNull();
  expect(byBrowser([one("x", "", 1)])[0]!.name).toBe("Unknown browser");
});

test("one not used since the server began to note it says so, and counts as unused after 30 days", () => {
  const sessions = [one("me", CHROME, 0, 0, true), one("a", FIREFOX, 80, null), one("b", FIREFOX, 70, null), one("c", SAFARI, 50, 20)];
  show(sessions, ago(40));
  expect(within(list()).getByText(/^2 sign-ins · not used since /)).toBeInTheDocument();
  // A date keeps its capital letter.
  expect(within(list()).getByText(/^Last used [A-Z]/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Sign out 2 not used for 30 days" })).toBeInTheDocument();
  expect(isIdle(sessions[1]!, ago(10))).toBe(false);
  expect(isIdle(sessions[1]!)).toBe(false);
});

test("it says after how many days an unused sign-in ends by itself", () => {
  const { container } = render(<SignedInDevices sessions={many} idleDays={30} loading={false} error={null} onRefresh={() => {}} />);
  expect(container).toHaveTextContent("leave one behind each time. A sign-in not used for 30 days ends by itself, unless an API token or a routine still needs it.");
});
