export function moveModelHash(hashes: readonly string[], from: number, to: number): string[] {
  const next = [...hashes];
  const [moved] = next.splice(from, 1);
  if (moved === undefined) return next;
  next.splice(Math.max(0, Math.min(to, next.length)), 0, moved);
  return next;
}
