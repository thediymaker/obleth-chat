// The layout of every signed-in page: what it leaves behind when nobody is signed in.

import { render, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";

const session = { phase: "loading" };
const clear = vi.fn(async () => {});
vi.mock("@/lib/session", () => ({ useSession: () => session }));
vi.mock("@/lib/folders/handles", () => ({ indexedDbStore: () => ({ clear }) }));
vi.mock("@/components/auth/auth-screen", () => ({ AuthScreen: () => <p>Sign in</p> }));
vi.mock("@/components/app-shell/signed-in-app", () => ({ SignedInApp: ({ children }: { children: React.ReactNode }) => <>{children}</> }));
vi.mock("@/components/hash-redirect", () => ({ HashRedirect: () => null }));
import SignedInLayout from "./layout";

beforeEach(() => clear.mockClear());

test("folders kept in this browser are forgotten once the session has ended, and only then", async () => {
  session.phase = "loading";
  const page = render(<SignedInLayout>chat</SignedInLayout>);
  for (const phase of ["error", "password-required", "ready"]) {
    session.phase = phase;
    page.rerender(<SignedInLayout>chat</SignedInLayout>);
  }
  expect(clear).not.toHaveBeenCalled();
  session.phase = "login";
  page.rerender(<SignedInLayout>chat</SignedInLayout>);
  await waitFor(() => expect(clear).toHaveBeenCalledTimes(1));
});
