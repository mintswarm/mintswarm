import { execFile } from "node:child_process";
import { join } from "node:path";

/** The hold limits `mintswarm-runner tool wall-clock` prints, in whole seconds. */
export interface Limits {
  /** Each stage's limit, by stage name. */
  readonly stages: ReadonlyMap<string, number>;
  /** The limit a step takes. */
  readonly default: number;
}

/** The limits read, or the one line saying why they could not be. */
export type LimitsRead =
  { readonly ok: true; readonly limits: Limits } | { readonly ok: false; readonly line: string };

/**
 * The runner binary: `$MSW_BIN_DIR/mintswarm-runner` when `MSW_BIN_DIR` is set and non-empty,
 * the checkout's `build/target/debug/mintswarm-runner` under `root` when it is unset, and null
 * when it is set but empty.
 */
export function runnerBinary(root: string, binDir: string | undefined): string | null {
  if (binDir === undefined) {
    return join(root, "build", "target", "debug", "mintswarm-runner");
  }
  return binDir === "" ? null : join(binDir, "mintswarm-runner");
}

/** `text` on one line: every run of line breaks becomes one space, with the ends trimmed. */
function oneLine(text: string): string {
  return text.replace(/[\r\n]+/g, " ").trim();
}

/** The failure for `what`. */
function failure(what: string): LimitsRead {
  return {
    ok: false,
    line: oneLine(`console-mcp: cannot read the hold limits from tool wall-clock: ${what}`),
  };
}

/** The limits in `stdout`, one JSON object of non-negative integer seconds with a `default`. */
function parseLimits(stdout: string): LimitsRead {
  let value: unknown;
  try {
    value = JSON.parse(stdout);
  } catch {
    return failure("its output is not JSON");
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return failure("its output is not a JSON object");
  }
  const stages = new Map<string, number>();
  let fallback: number | undefined;
  for (const [key, seconds] of Object.entries(value as Record<string, unknown>)) {
    if (typeof seconds !== "number" || !Number.isSafeInteger(seconds) || seconds < 0) {
      return failure(`the limit of ${key} is not a whole number of seconds`);
    }
    if (key === "default") {
      fallback = seconds;
    } else {
      stages.set(key, seconds);
    }
  }
  return fallback === undefined
    ? failure("its output has no default")
    : { ok: true, limits: { stages, default: fallback } };
}

/**
 * Runs `<binary> --work-dir <runnerDir> tool wall-clock` and reads the limits it prints. A run
 * that cannot start, exits non-zero or prints anything else is a failure line, with the tool's
 * stderr when it wrote one.
 */
export function readLimits(binary: string, runnerDir: string): Promise<LimitsRead> {
  return new Promise((resolve) => {
    execFile(
      binary,
      ["--work-dir", runnerDir, "tool", "wall-clock"],
      { encoding: "utf8" },
      (error, stdout, stderr) => {
        if (error !== null) {
          const said = stderr.trim();
          resolve(failure(said === "" ? error.message : said));
          return;
        }
        resolve(parseLimits(stdout));
      },
    );
  });
}

/**
 * The runner stage kinds, by `JobKind` value name, with the stage name `tool wall-clock` keys
 * their limit by. Every other kind is a step.
 */
export const STAGE_KINDS: Readonly<Record<string, string>> = {
  JOB_KIND_ANALYSE: "analyse",
  JOB_KIND_DESIGN: "design",
  JOB_KIND_DECOMPOSE: "decompose",
  JOB_KIND_PLAN: "plan",
  JOB_KIND_ASSESS: "assess",
  JOB_KIND_IMPLEMENT: "implement",
  JOB_KIND_ADDRESS: "address",
  JOB_KIND_SUMMARISE_GATES: "gates",
  JOB_KIND_REVIEW: "review",
  JOB_KIND_LANDING_JUDGE: "landing",
};

/**
 * The hold limit of a job of `kind`, a `JobKind` value name, in seconds: a stage kind's listed
 * limit when the tool printed its stage, and the default for every other kind.
 */
export function holdLimitSeconds(limits: Limits, kind: string): number {
  const stage = Object.hasOwn(STAGE_KINDS, kind) ? STAGE_KINDS[kind] : undefined;
  return (stage === undefined ? undefined : limits.stages.get(stage)) ?? limits.default;
}
