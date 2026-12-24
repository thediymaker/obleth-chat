"use client";

import dynamic from "next/dynamic";

const UsagePage = dynamic(() => import("@/components/settings/usage-page").then((m) => m.UsagePage));

export default function Page() {
  return <UsagePage />;
}
