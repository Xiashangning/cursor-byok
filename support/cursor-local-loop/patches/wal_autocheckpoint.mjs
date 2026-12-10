// Every session DB opens with SQLite's default 1000-page WAL autocheckpoint,
// which leaves a 4 MiB -wal file beside each conversation. These stores are
// written in short single-row upserts and read back whole, so capping the WAL
// at 100 pages keeps the file near 400 KiB with no measurable write cost.
export const id = "runtime.wal-autocheckpoint.v1";

const ORIGINAL = "PRAGMA wal_autocheckpoint = 1000;";
const REPLACEMENT = "PRAGMA wal_autocheckpoint = 100;";

export function apply(source) {
  const sites = source.split(ORIGINAL).length - 1;
  if (sites !== 1) throw new Error(`wal_autocheckpoint patch expects one site, found ${sites}`);
  return source.split(ORIGINAL).join(REPLACEMENT);
}