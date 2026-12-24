// The provisioned SDK is the reference for the Rust port. Its pin must name the
// same release as the port does.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { URL } from "node:url";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const sdk = "@earendil-works/pi-coding-agent";
const ported = read("../../crates/spore-agent/src/native.rs").match(
  /pub const PI_VERSION: &str = "([^"]+)";/,
)?.[1];

test("the manifest pins the Pi release that the Rust port names", () => {
  assert.ok(ported, "PI_VERSION was not found");
  const manifest = JSON.parse(read("../package.json"));
  assert.equal(manifest.dependencies[sdk], ported);
});

test("the lockfile resolves the pinned release with an integrity hash", () => {
  const lock = JSON.parse(read("../package-lock.json"));
  const entry = lock.packages[`node_modules/${sdk}`];
  assert.equal(entry.version, ported);
  assert.match(entry.integrity, /^sha512-/);
});
