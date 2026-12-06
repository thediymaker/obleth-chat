"use client";

import dynamic from "next/dynamic";
import { useParams } from "next/navigation";

const RoutinePage = dynamic(() => import("@/components/routines/routines-page").then((m) => m.RoutinePage));

export default function Page() {
  const { id } = useParams<{ id: string }>();
  return <RoutinePage id={decodeURIComponent(id)} />;
}
