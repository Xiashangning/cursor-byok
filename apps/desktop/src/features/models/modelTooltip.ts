/** Client-facing tooltip markdown: the bold display name always precedes the note. */
export function modelTooltipMarkdown(displayName: string, note: string): string {
  const title = displayName.trim() ? `**${displayName.trim()}**` : "";
  const body = note.trim() ? note : "";
  return [title, body].filter(Boolean).join("<br>");
}

/** Plugin hover markdown mirrors the catalog: note block, quota, then dynamic notes. */
export function pluginTooltipMarkdown(
  displayName: string,
  description: string,
  quotaSummary: string | null,
  modelNote: string | null,
): string {
  const note = description.trimEnd();
  const dynamic = [
    quotaSummary ? `<i>${quotaSummary.replace(/\n/g, "<br>")}</i>` : "",
    modelNote ? `<u>${modelNote}</u>` : "",
  ].filter(Boolean).join("\n\n");
  const body = note.trim()
    ? dynamic ? `${note}<br><br>${dynamic}` : note
    : dynamic;
  return modelTooltipMarkdown(displayName, body);
}
