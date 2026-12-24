import { chatPage, rememberChatPage } from "@/lib/chat-page";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, expect, test, vi } from "vitest";
const fake = vi.hoisted(() => ({ request: vi.fn(), clearSession: vi.fn(), csrfToken: "", onUnauthorized: (_: unknown) => {} }));
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: fake }));
import { ApiError } from "@/lib/api";
import { AuthScreen } from "./auth-screen";
import { SessionProvider, useSession } from "@/lib/session";

function Page() {
  const { phase, signOut } = useSession();
  if (phase !== "ready") return <AuthScreen />;
  return (
    <>
      <p>Private chats</p>
      <button onClick={() => signOut()}>Sign out</button>
    </>
  );
}

let logout: () => Promise<unknown>;
beforeEach(() => {
  fake.request.mockReset();
  fake.clearSession.mockReset();
  fake.request.mockImplementation(async (path: string) => {
    if (path === "/api/session") return { authenticated: true, user: { id: "u1", username: "ana", display_name: "Ana", role: "user" }, csrfToken: "t" };
    if (path === "/api/auth/logout") return logout();
    throw new Error(`unexpected ${path}`);
  });
});

function show() {
  const queries = new QueryClient();
  queries.setQueryData(["private"], "secret");
  render(
    <QueryClientProvider client={queries}>
      <SessionProvider>
        <Page />
      </SessionProvider>
    </QueryClientProvider>,
  );
  return queries;
}

test("a sign-out the server did not take says so, hides the app and offers to try again", async () => {
  logout = () => Promise.reject(new ApiError("Service unavailable", 503));
  const queries = show();
  await userEvent.click(await screen.findByRole("button", { name: "Sign out" }));
  expect(await screen.findByRole("heading", { name: "You are still signed in" })).toBeInTheDocument();
  expect(screen.getByText("Service unavailable")).toBeInTheDocument();
  expect(screen.queryByText("Private chats")).toBeNull();
  expect(screen.queryByRole("button", { name: /Sign in/ })).toBeNull();
  expect(queries.getQueryData(["private"])).toBeUndefined();
  expect(fake.clearSession).not.toHaveBeenCalled();

  logout = () => Promise.resolve({});
  await userEvent.click(screen.getByRole("button", { name: "Try signing out again" }));
  await waitFor(() => expect(fake.clearSession).toHaveBeenCalled());
  expect(screen.queryByRole("heading", { name: "You are still signed in" })).toBeNull();
});

test("a sign-out the server answers shows the sign-in page and forgets the tab's app conversations", async () => {
  logout = () => Promise.resolve({});
  sessionStorage.setItem("obleth-chat:app-chat:u1:k7f3q2xm", "[]");
  rememberChatPage("/chat/c1");
  sessionStorage.setItem("something-else", "kept");
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Sign out" }));
  await waitFor(() => expect(fake.clearSession).toHaveBeenCalled());
  await act(async () => {});
  expect(screen.queryByText("Private chats")).toBeNull();
  expect(screen.queryByRole("heading", { name: "You are still signed in" })).toBeNull();
  expect(sessionStorage.getItem("obleth-chat:app-chat:u1:k7f3q2xm")).toBeNull();
  expect(chatPage()).toBe("/");
  expect(sessionStorage.getItem("something-else")).toBe("kept");
});
