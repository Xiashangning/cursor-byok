// Cursor Guide answers product questions by reading cursor.com/llms.txt. BYOK has
// no Cursor product surface to document, so the three Task-tool catalogs must not
// advertise it as a subagent type.
export const id = "runtime.no-cursor-guide.v1";

const OFFERED = "includeCursorGuideSubagent:true";
const OMITTED = "includeCursorGuideSubagent:false";

export function apply(source) {
  const sites = source.split(OFFERED).length - 1;
  if (sites !== 3) throw new Error(`no_cursor_guide patch expects three call sites, found ${sites}`);
  return source.split(OFFERED).join(OMITTED);
}
