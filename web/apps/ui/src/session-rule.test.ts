// @vitest-environment node
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { ESLint } from "eslint";
import { describe, expect, it } from "vitest";

// The check of the session rule in web/eslint.config.mjs: every form in the fixture that reads
// a cookie or a store is refused.
const webRoot = join(import.meta.dirname, "..", "..", "..");
const fixture = join(import.meta.dirname, "..", "fixtures", "session-rule.ts");
const SESSION_RULES = new Set([
  "no-restricted-globals",
  "no-restricted-properties",
  "no-restricted-syntax",
]);

describe("the session lint rule", () => {
  it("refuses every form in the fixture", { timeout: 60_000 }, async () => {
    const eslint = new ESLint({ cwd: webRoot, ignore: false });
    const [result] = await eslint.lintFiles([fixture]);
    const refused = new Set(
      (result?.messages ?? [])
        .filter((message) => message.ruleId !== null && SESSION_RULES.has(message.ruleId))
        .map((message) => message.line),
    );
    const lines = readFileSync(fixture, "utf8").split("\n");
    const forms = lines.flatMap((line, index) => (line.startsWith("export ") ? [index + 1] : []));
    expect(forms).toHaveLength(10);
    expect(forms.filter((line) => !refused.has(line))).toEqual([]);
  });
});
