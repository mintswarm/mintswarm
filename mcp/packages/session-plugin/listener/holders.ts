// The session listener's reading of the holder records: the `.mintswarm/job/holder.json` file
// msw-new-job writes into each dogfood job's worktree, naming the session that holds the job.
// The worktrees sit under the main checkout's `.mintswarm/worktrees/`, and the main checkout is
// found from any of its worktrees through git's common directory.
import { execFile } from "node:child_process";
import { readFile, readdir } from "node:fs/promises";
import { dirname, join } from "node:path";

/** One holder record: the session holding a job, with the job's repository, issue and branch. */
export interface HolderRecord {
  readonly session: string;
  /** `owner/name`. */
  readonly repository: string;
  readonly issue: number;
  readonly branch: string;
}

/** The job worktrees' directory, under the main checkout. */
export const WORKTREES = ".mintswarm/worktrees";

/** The holder record's path, under a job worktree. */
export const HOLDER_FILE = ".mintswarm/job/holder.json";

/**
 * The main checkout of the repository `root` is in, the main checkout itself or a linked
 * worktree: the parent of git's common directory. Undefined when git cannot say.
 */
export function mainCheckout(root: string): Promise<string | undefined> {
  return new Promise((resolve) => {
    execFile(
      "git",
      ["-C", root, "rev-parse", "--path-format=absolute", "--git-common-dir"],
      (error, stdout) => {
        const common = stdout.trim();
        resolve(error === null && common !== "" ? dirname(common) : undefined);
      },
    );
  });
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The holder record a parsed file holds; undefined for anything else. */
export function holderOf(value: unknown): HolderRecord | undefined {
  if (
    !isRecord(value) ||
    typeof value["session"] !== "string" ||
    value["session"] === "" ||
    typeof value["repository"] !== "string" ||
    typeof value["issue"] !== "number" ||
    typeof value["branch"] !== "string"
  ) {
    return undefined;
  }
  return {
    session: value["session"],
    repository: value["repository"],
    issue: value["issue"],
    branch: value["branch"],
  };
}

/**
 * Every holder record under `main`'s job worktrees, in the worktrees' name order. A worktree
 * without a record, or with a file that is unreadable or no record, is skipped.
 */
export async function readHolders(main: string): Promise<HolderRecord[]> {
  let names: string[];
  try {
    names = (await readdir(join(main, WORKTREES))).sort();
  } catch {
    return [];
  }
  const records: HolderRecord[] = [];
  for (const name of names) {
    let record: HolderRecord | undefined;
    try {
      record = holderOf(
        JSON.parse(await readFile(join(main, WORKTREES, name, HOLDER_FILE), "utf8")),
      );
    } catch {
      record = undefined;
    }
    if (record !== undefined) {
      records.push(record);
    }
  }
  return records;
}
