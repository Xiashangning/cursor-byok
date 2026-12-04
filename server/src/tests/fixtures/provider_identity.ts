import { defineProviderPlugin } from "cursor-byok:plugin";

const upstream = " org/same:[context=x]\n模型 ";
function provider(id: string) {
  return {
    id,
    displayName: id,
    providerType: "test",
    models: { list: () => Promise.resolve([{ id: upstream, displayName: "Same model" }]) },
    invoke(input, output) {
      output.emit({ type: "text-start" });
      output.emit({ type: "text-delta", text: `${id}|${input.model.id}` });
      output.emit({ type: "text-end" });
      output.emit({ type: "done", reason: "stop" });
      return Promise.resolve({ status: "completed" });
    },
  };
}

export default defineProviderPlugin({ providers: [provider("first"), provider("second-a.b_c")] });
