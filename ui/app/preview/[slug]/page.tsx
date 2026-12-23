"use client";

import { useParams, useSearchParams } from "next/navigation";
import { Suspense } from "react";
import { AuthScreen } from "@/components/auth/auth-screen";
import { PreviewOpener } from "@/components/workspace/preview-opener";
import { useSession } from "@/lib/session";

/** A workspace preview's address, opened on its own without Chat's sidebar. Signing
 * in happens at the same address, so the preview opens afterwards. */
export default function Page() {
  const { phase } = useSession();
  if (phase !== "ready") return <AuthScreen />;
  // The page reads where to land from the URL, which needs a Suspense boundary.
  return (
    <Suspense>
      <Opener />
    </Suspense>
  );
}

function Opener() {
  const { slug } = useParams<{ slug: string }>();
  const search = useSearchParams();
  return <PreviewOpener slug={slug} path={search.get("path")} query={search.get("query")} />;
}
