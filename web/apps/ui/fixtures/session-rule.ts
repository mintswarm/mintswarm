// Every line below must be refused by the session rule of web/eslint.config.mjs; the check of
// the config, apps/ui/src/session-rule.test.ts, lints this file. eslint.config.mjs ignores it.
export const a = document.cookie;
export const b = window.document.cookie;
export const c = globalThis.document.cookie;
export const d = document["cookie"];
export const e = localStorage;
export const f = sessionStorage;
export const g = cookieStore;
export const h = window.localStorage;
export const i = globalThis.sessionStorage;
export const j = window["localStorage"];
