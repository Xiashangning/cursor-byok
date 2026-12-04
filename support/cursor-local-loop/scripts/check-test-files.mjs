#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const ignored = new Set(["generated", "node_modules"]);

function testFiles(directory) {
  const files = [];
  for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
    if (ignored.has(entry.name)) continue;
    const absolute = path.join(directory, entry.name);
    if (entry.isDirectory()) files.push(...testFiles(absolute));
    else if (entry.isFile() && entry.name.endsWith(".test.mjs")) files.push(absolute);
  }
  return files;
}

const files = testFiles(root).sort();
if (files.length === 0) {
  console.error("local-loop test files are missing");
  process.exitCode = 1;
} else {
  for (const filename of files) {
    const name = path.relative(root, filename);
    const source = fs.readFileSync(filename, "utf8");
    if (source.length === 0 || !/\btest\s*\(/.test(source)) {
      console.error(`test file has no real test: ${name}`);
      process.exitCode = 1;
    }
  }
  console.log(files.map((filename) => path.relative(root, filename)).join("\n"));
}