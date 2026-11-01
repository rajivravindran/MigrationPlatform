import { redirect } from "next/navigation";

/**
 * Starting a job now happens in the "Upload a file" dialog on Jobs (DEF-001).
 * Old links keep working; `?template_id=` (or `?template=`) preselects that
 * template in the dialog (`/jobs?upload=1&preselect=N`).
 */
export default function NewJobPage({ searchParams }: { searchParams?: Record<string, string | string[] | undefined> }) {
  const raw = searchParams?.template_id ?? searchParams?.template;
  const template = Array.isArray(raw) ? raw[0] : raw;
  redirect(template && /^\d+$/.test(template) ? `/jobs?upload=1&preselect=${template}` : "/jobs?upload=1");
}
