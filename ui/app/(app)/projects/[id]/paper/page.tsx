"use client";

import dynamic from "next/dynamic";

const ProjectPaper = dynamic(() => import("@/components/paper/paper-page").then((m) => m.ProjectPaper));
const ProjectTabGuard = dynamic(() => import("@/components/projects/project-frame").then((m) => m.ProjectTabGuard));

export default function Page() {
  return <ProjectTabGuard tab="paper">{(projectId) => <ProjectPaper key={projectId} projectId={projectId} />}</ProjectTabGuard>;
}
