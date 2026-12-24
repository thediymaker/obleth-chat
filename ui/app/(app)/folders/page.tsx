"use client";

import dynamic from "next/dynamic";

const FoldersPage = dynamic(() => import("@/components/folders/folders-page").then((m) => m.FoldersPage));

export default function Page() {
  return <FoldersPage />;
}
