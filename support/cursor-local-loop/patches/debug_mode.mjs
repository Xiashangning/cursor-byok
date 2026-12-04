// Refresh Debug configuration at the agent-loop consumption point after an
// approved in-turn mode switch. The client creates the configuration while
// approving SwitchMode; the original Agent context does not contain it yet.
export const id = "runtime.debug-mode-context.v1";

const ANCHOR =
  "const modeReminder=stateHandler.generateModeChangeContent(this.config,requestContext,previousMode);";
const REFRESH = `if(currentMode===AgentMode.DEBUG&&previousMode!==AgentMode.DEBUG&&requestContext.debugModeConfig===void 0){const refreshed=await this.resourceAccessor.get(requestContextExecutorResource).execute(ctx,new RequestContextArgs());if(refreshed.result.case==="success"&&refreshed.result.value.requestContext?.debugModeConfig!==void 0){requestContext.debugModeConfig=refreshed.result.value.requestContext.debugModeConfig}}`;

export function apply(source) {
  const first = source.indexOf(ANCHOR);
  if (first < 0) throw new Error("debug_mode patch anchor not found: mode-change-reminder");
  if (source.indexOf(ANCHOR, first + ANCHOR.length) >= 0) {
    throw new Error("debug_mode patch anchor is not unique: mode-change-reminder");
  }
  return source.slice(0, first) + REFRESH + ANCHOR + source.slice(first + ANCHOR.length);
}
