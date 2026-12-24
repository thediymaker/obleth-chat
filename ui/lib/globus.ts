// Globus as this server knows it for the signed-in person: the shape GET /api/globus
// answers and the query over it. Read by the person's section on Settings ›
// Connections and by the administrator's card on Administration › System.

import { useQuery } from "@tanstack/react-query";
import { ApiError, api } from "@/lib/api";
import { useCapabilities } from "@/lib/queries";
import { useSession } from "@/lib/session";

/** Globus as GET /api/globus answers for this person. */
export interface GlobusView {
  configured: boolean;
  connectionId?: string;
  enabled?: boolean;
  optedOut?: boolean;
  account?: { state: "none" | "connected" | "reconnect"; identity?: string | null; name?: string | null };
  /** Only for administrators. */
  clientId?: string;
  hasSecret?: boolean;
  redirectUri?: string;
  redirectAllowed?: boolean;
  people?: number;
  /** After Disconnect: whether Globus took the revocation. */
  revoked?: boolean;
  /** After saving the app: whether Globus was reached to check its client ID and secret. */
  checked?: boolean;
}

export const globusKey = ["globus"] as const;

export function useGlobus() {
  const signedIn = useSession().phase === "ready";
  const on = !!useCapabilities().data?.features?.connections;
  return useQuery({
    queryKey: globusKey,
    queryFn: () => api.request<GlobusView>("/api/globus"),
    enabled: signedIn && on,
    retry: (failures, error) => !(error instanceof ApiError && error.code === "feature_off") && failures < 2,
  });
}
