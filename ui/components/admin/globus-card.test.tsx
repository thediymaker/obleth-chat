import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { vi } from "vitest";
import type { GlobusView } from "@/components/connections/globus-section";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { ApiError } from "@/lib/api";
import { GlobusSetupCard } from "./globus-card";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));

const set = (more: Partial<GlobusView> = {}): GlobusView => ({ configured: true, connectionId: "g1", enabled: true, optedOut: false, account: { state: "none" }, ...more });
const admin = (more: Partial<GlobusView> = {}): Partial<GlobusView> => ({ redirectUri: "https://chat.example.edu/api/globus/callback", redirectAllowed: true, ...more });

afterEach(() => vi.unstubAllGlobals());

test("an administrator registers the app with the redirect address shown, and the secret is sent once", async () => {
  const calls = mockApi((_path, options) => (options.method === "PUT" ? { ...set(), ...admin({ clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", hasSecret: true, people: 0 }) } : { configured: false, ...admin() }), { connections: true });
  renderPage(<GlobusSetupCard />);
  expect(await screen.findByLabelText("Redirect address")).toHaveValue("https://chat.example.edu/api/globus/callback");
  expect(screen.getByText(/not a native app/)).toBeInTheDocument();
  await userEvent.type(screen.getByLabelText("Client ID"), " 8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70 ");
  await userEvent.type(screen.getByLabelText("Client secret"), "s3cret/+=");
  await userEvent.click(screen.getByRole("button", { name: "Set up Globus" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/globus/app", method: "PUT", body: { clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", clientSecret: "s3cret/+=" } }));
  expect(await screen.findByText("8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70")).toBeInTheDocument();
  expect(screen.getByText(/0 people connected/)).toBeInTheDocument();
  expect(screen.queryByLabelText("Client secret")).toBeNull();
});

test("a client ID and secret Globus refuses are not saved, and the form says so", async () => {
  mockApi((_path, options) => (options.method === "PUT" ? new ApiError("Globus did not accept this client ID and secret. Check both at app.globus.org and enter them again.", 400) : { configured: false, ...admin() }), { connections: true });
  renderPage(<GlobusSetupCard />);
  await userEvent.type(await screen.findByLabelText("Client ID"), "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70");
  await userEvent.type(screen.getByLabelText("Client secret"), "wrong");
  await userEvent.click(screen.getByRole("button", { name: "Set up Globus" }));
  expect(await screen.findByText(/Globus did not accept this client ID and secret/)).toBeInTheDocument();
  expect(screen.getByLabelText("Client secret")).toBeInTheDocument();
});

test("when Globus cannot be reached to check them, the app is saved and the toast says they were not checked", async () => {
  vi.mocked(toast).mockClear();
  mockApi((_path, options) => (options.method === "PUT" ? { ...set(), ...admin({ clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", hasSecret: true, people: 0 }), checked: false } : { configured: false, ...admin() }), { connections: true });
  renderPage(<GlobusSetupCard />);
  await userEvent.type(await screen.findByLabelText("Client ID"), "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70");
  await userEvent.type(screen.getByLabelText("Client secret"), "s3cret");
  await userEvent.click(screen.getByRole("button", { name: "Set up Globus" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Globus is set up, but the client ID and secret could not be checked with Globus. If connecting fails, check both at app.globus.org."));
});

test("an address Globus will not take is pointed out", async () => {
  mockApi(() => ({ configured: false, ...admin({ redirectUri: "http://chat.example.edu/api/globus/callback", redirectAllowed: false }) }), { connections: true });
  renderPage(<GlobusSetupCard />);
  expect(await screen.findByRole("alert")).toHaveTextContent("Globus takes only https addresses, or http on localhost");
});


test("a set-up app can be changed or removed, and removing says whose sign-ins end", async () => {
  const calls = mockApi((_path, options) => (options.method === "DELETE" ? { configured: false, ...admin() } : { ...set(), ...admin({ clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", hasSecret: true, people: 2 }) }), { connections: true });
  renderPage(<GlobusSetupCard />);
  expect(await screen.findByText(/2 people connected/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Change app" })).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Remove Globus" }));
  const dialog = screen.getByRole("alertdialog");
  expect(dialog).toHaveTextContent("The Globus sign-ins of 2 people are revoked");
  await userEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(calls.find((c) => c.method === "DELETE")?.path).toBe("/api/globus/app"));
  expect(await screen.findByRole("button", { name: "Set up Globus" })).toBeInTheDocument();
});
