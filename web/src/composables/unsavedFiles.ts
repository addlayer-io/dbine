// Unsaved project file tabs across DBine's windows. Each window reports its
// unsaved tabs to the backend (projectWatch.ts, `files_report`); a project
// file tab goes with an id that names its project and path, so another
// window can tell which file it is (bulk format never writes one).

/** The id a window reports an unsaved project file tab with. */
export function unsavedFileId(projectId: string, path: string): string {
  return `file\u0000${projectId}\u0000${path}`;
}

/** Whether some window reported unsaved edits to that file. */
export function unsavedInAnyWindow(reported: { id: string }[] | null | undefined, projectId: string, path: string): boolean {
  const id = unsavedFileId(projectId, path);
  return Array.isArray(reported) && reported.some((r) => r.id === id);
}
