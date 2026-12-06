"use client";

import dynamic from "next/dynamic";

const RoutinesPage = dynamic(() => import("@/components/routines/routines-page").then((m) => m.RoutinesPage));

export default function Page() {
  return <RoutinesPage />;
}
