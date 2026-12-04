import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { compile } from "sass";

function source(path) {
  return fileURLToPath(new URL(path, import.meta.url));
}

function styles(path) {
  return compile(source(path), { style: "expanded" }).css;
}

test("window theme compiles with distinct canvas, panel, route, and cache roles", () => {
  const css = styles("../styles/globals.scss");

  assert.match(css, /--vscode-editor-background: #15181C/);
  assert.match(css, /--vscode-editorWidget-background: #1C2127/);
  assert.match(css, /--vscode-focusBorder: #4D9DE0/);
  assert.match(css, /--vscode-testing-iconPassed: #48A999/);
  assert.match(css, /--vscode-editor-background: #F4F6F8/);
  assert.match(css, /--vscode-descriptionForeground: #64707C/);
  assert.match(css, /--vscode-focusBorder: #2474B5/);
  assert.match(css, /--vscode-testing-iconPassed: #187C6D/);
});

test("navigation keeps a route-colored current-position marker and compact narrow-window spacing", () => {
  const layout = styles("./AppLayout.module.scss");
  const frame = styles("./AppFrame.module.scss");

  assert.match(layout, /a\[aria-current=page\]/);
  assert.match(layout, /box-shadow: inset 3px 0 0 var\(--vscode-focusBorder\)/);
  assert.match(layout, /@media \(max-width: 1040px\)/);
  assert.match(layout, /--app-page-padding: 14px/);
  assert.match(frame, /@media \(max-width: 1040px\)/);
  assert.match(frame, /--app-menu-width: 176px/);
});

test("keyboard focus remains visible and reduced motion is global", () => {
  const global = styles("../styles/globals.scss");
  const controls = [
    "../shared/ui/FormControls.module.scss",
    "../shared/ui/Select.module.scss",
    "../shared/ui/ModelSelect.module.scss",
    "../shared/ui/MarkdownInput.module.scss",
    "../shared/ui/Switch.module.scss",
    "../shared/ui/Checkbox.module.scss",
    "./WindowControls.module.scss",
  ].map(styles).join("\n");

  assert.match(global, /:focus-visible/);
  assert.match(global, /outline: 2px solid var\(--vscode-focusBorder\)/);
  assert.match(global, /@media \(prefers-reduced-motion: reduce\)/);
  assert.match(global, /animation-duration: 0.01ms !important/);
  assert.match(global, /transition-duration: 0.01ms !important/);
  assert.ok(!controls.includes("outline: 1px solid var(--vscode-focusBorder)"));
  assert.match(controls, /:focus-visible/);
  assert.match(controls, /outline: 2px solid var\(--vscode-focusBorder\)/);
});
