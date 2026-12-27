import test from "node:test";
import assert from "node:assert/strict";
import { formatTag } from "./formatter.mjs";

test("formatTag trims and lowercases", () => {
  assert.equal(formatTag("  Rust  "), "rust");
});
