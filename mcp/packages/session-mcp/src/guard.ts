import type { Stats } from "node:fs";
import { lstat } from "node:fs/promises";
import { join } from "node:path";

/** The start of the line every tool answers with when the guard fails. */
export const GUARD_LINE =
  "the session MCP works only in the main working tree of a mintswarm checkout";

/** The guard's verdict: pass, or the one line every tool answers with. */
export type GuardOutcome = { readonly ok: true } | { readonly ok: false; readonly line: string };

/** The entry at `path` as `lstat` sees it, never following a link, or null when there is none. */
async function entry(path: string): Promise<Stats | null> {
  try {
    return await lstat(path);
  } catch {
    return null;
  }
}

/**
 * Checks that `root` is the main working tree of a mintswarm checkout: its `.git` is a directory,
 * not the file a linked worktree has, and its `.mintswarm/dogfood/project-setup.yaml` is a regular
 * file. Neither is followed when it is a link.
 */
export async function checkGuard(root: string): Promise<GuardOutcome> {
  const git = join(root, ".git");
  const gitEntry = await entry(git);
  if (gitEntry === null) {
    return { ok: false, line: `${GUARD_LINE}: ${git} is missing` };
  }
  if (!gitEntry.isDirectory()) {
    return { ok: false, line: `${GUARD_LINE}: ${git} is not a directory` };
  }
  const setup = join(root, ".mintswarm", "dogfood", "project-setup.yaml");
  const setupEntry = await entry(setup);
  if (setupEntry === null) {
    return { ok: false, line: `${GUARD_LINE}: ${setup} is missing` };
  }
  if (!setupEntry.isFile()) {
    return { ok: false, line: `${GUARD_LINE}: ${setup} is not a regular file` };
  }
  return { ok: true };
}
