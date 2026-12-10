import assert from "node:assert/strict";
import test from "node:test";
import { modelTooltipMarkdown, pluginTooltipMarkdown } from "../src/features/models/modelTooltip.ts";

test("preview mirrors the client tooltip with the bold display name prefix", () => {
  assert.equal(modelTooltipMarkdown("Local Model", "Local note"), "**Local Model**<br>Local note");
  assert.equal(modelTooltipMarkdown(" Local Model ", "Local note"), "**Local Model**<br>Local note");
  assert.equal(modelTooltipMarkdown("Local Model", ""), "**Local Model**");
  assert.equal(modelTooltipMarkdown("Local Model", "   "), "**Local Model**");
  assert.equal(modelTooltipMarkdown("", ""), "");
});

test("plugin preview includes the live quota and note suffix", () => {
  assert.equal(
    pluginTooltipMarkdown(
      "Kimi",
      "Kimi K2",
      "额度：\n- 周额度 70%",
      "限免 · 1x 额度消耗",
    ),
    "**Kimi**<br>Kimi K2<br><br><i>额度：<br>- 周额度 70%</i>\n\n<u>限免 · 1x 额度消耗</u>",
  );
  assert.equal(
    pluginTooltipMarkdown("Kimi", "  ", "额度：\n- 周额度 70%", null),
    "**Kimi**<br><i>额度：<br>- 周额度 70%</i>",
  );
  assert.equal(
    pluginTooltipMarkdown("Kimi", "Kimi K2", null, null),
    "**Kimi**<br>Kimi K2",
  );
});
