import { api, type DesktopSettings } from "../api";

// Desktop settings share one SQLite row. Serialize read-modify-write updates so
// concurrent UI actions cannot drop each other's fields.
let writes: Promise<unknown> = Promise.resolve();

export function readDesktopSettings(): Promise<DesktopSettings> {
  return api.desktopSettings();
}

export function updateDesktopSettings(
  patch: Partial<DesktopSettings>,
): Promise<DesktopSettings> {
  const write = writes.then(async () => {
    const current = await api.desktopSettings();
    return api.setDesktopSettings({ ...current, ...patch });
  });
  writes = write.catch(() => {});
  return write;
}
