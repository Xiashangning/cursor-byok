import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

interface PackageJson {
  scripts: Record<string, string>;
}

const packagePath = fileURLToPath(new URL("../package.json", import.meta.url));

test("dev:web pins the standalone server to the port Vite waits for", () => {
  const scripts = (JSON.parse(readFileSync(packagePath, "utf8")) as PackageJson).scripts;
  const command = scripts["dev:web"];
  assert.ok(command, "dev:web script is missing");

  const listen = /CURSOR_LISTEN_ADDR=([0-9.]+:\d+)/.exec(command)?.[1];
  const wait = /wait-on http-get:\/\/([^/]+)\//.exec(command)?.[1];
  assert.ok(listen, `dev:web must set CURSOR_LISTEN_ADDR: ${command}`);
  assert.equal(listen, wait, `dev:web must wait for the pinned server port: ${command}`);
});
