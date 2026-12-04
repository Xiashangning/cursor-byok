// Controlled source patches for createManagedLocalAgentClient and serveRun.
// Tool availability belongs to the managed-client factory; goal continuation
// is host-owned, so hostContinuesGoals is not restricted here.
// Agent turns and inbound dispatch retain the official serveRun behavior.
export const id = "runtime.explicit-clients.v3";

const REPLACEMENTS = [
  {
    name: "explicit-tool-availability",
    search:
      "const toolAvailability=options2.hostContinuesGoals===true?{goalTools:true}:{};",
    replace:
      'const toolAvailability=options2.toolAvailability;if(toolAvailability===void 0)throw new Error("BYOK local-loop requires explicit toolAvailability");',
  },
  {
    name: "preserve-subagent-catalog-description",
    search:
      'parentRequestedModelName:wire.parentRequestedModelName===""?void 0:wire.parentRequestedModelName,models:modelsFromWire(wire)',
    replace:
      'parentRequestedModelName:wire.parentRequestedModelName===""?void 0:wire.parentRequestedModelName,description:wire.description,models:modelsFromWire(wire)',
  },
  {
    name: "render-subagent-catalog-description",
    search:
      'return{modelsBySlug,normalizeSlugAlias:slug=>config2.aliasToSlug.get(slug)??slug}',
    replace:
      'return{modelsBySlug,normalizeSlugAlias:slug=>config2.aliasToSlug.get(slug)??slug,...config2.description===void 0?{}:{description:config2.description}}',
  },

];

function replaceExactlyOnce(source, replacement) {
  const { name, search, replace } = replacement;
  const first = source.indexOf(search);
  if (first < 0) throw new Error(`serve_run patch anchor not found: ${name}`);
  if (source.indexOf(search, first + search.length) >= 0) {
    throw new Error(`serve_run patch anchor is not unique: ${name}`);
  }
  return source.slice(0, first) + replace + source.slice(first + search.length);
}

export function apply(source) {
  let patched = source;
  for (const replacement of REPLACEMENTS) {
    patched = replaceExactlyOnce(patched, replacement);
  }
  return patched;
}