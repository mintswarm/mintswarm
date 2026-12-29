import { existsSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import js from "@eslint/js";
import { defineConfig, globalIgnores } from "eslint/config";
import tseslint from "typescript-eslint";

// Web code never reads or stores a session token: the session lives only in the edge's cookie.
const SESSION_MESSAGE =
  "The session lives only in the edge's HttpOnly cookie; web code keeps no token";
const STORES = ["localStorage", "sessionStorage", "cookieStore"];

// A derived pack's rules, taken in when its file is present.
const extraPath = join(import.meta.dirname, "eslint.extra.config.mjs");
const extraUrl = pathToFileURL(extraPath).href;
const extra = existsSync(extraPath) ? (await import(extraUrl)).default : [];

export default defineConfig(
  globalIgnores(["dist/", "coverage/", "apps/ui/fixtures/"]),
  js.configs.recommended,
  tseslint.configs.strictTypeChecked,
  tseslint.configs.stylisticTypeChecked,
  {
    languageOptions: {
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
  },
  {
    files: ["**/*.{ts,tsx}"],
    rules: {
      "no-restricted-globals": [
        "error",
        ...STORES.map((name) => ({ name, message: SESSION_MESSAGE })),
      ],
      "no-restricted-properties": [
        "error",
        { object: "document", property: "cookie", message: SESSION_MESSAGE },
        ...["window", "globalThis"].flatMap((object) =>
          STORES.map((property) => ({ object, property, message: SESSION_MESSAGE })),
        ),
      ],
      // `cookie` on any object, however `document` is reached: `window.document.cookie`,
      // `globalThis.document.cookie`, `document["cookie"]`.
      "no-restricted-syntax": [
        "error",
        { selector: "MemberExpression[property.name='cookie']", message: SESSION_MESSAGE },
        { selector: "MemberExpression[property.value='cookie']", message: SESSION_MESSAGE },
      ],
    },
  },
  {
    files: ["**/*.js", "**/*.mjs", "**/*.cjs"],
    extends: [tseslint.configs.disableTypeChecked],
  },
  extra,
);
