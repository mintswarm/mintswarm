import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
  accessSync,
  constants,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { delimiter, isAbsolute, join } from "node:path";

/**
 * Where the console MCP keeps its mintswarm session tokens, one per plane origin. No method ever
 * puts a token in an error message, a `warn` line or a child's argv.
 */
export interface TokenStore {
  /** The token stored for `origin`, or undefined when none is. */
  read(origin: string): Promise<string | undefined>;
  /** Stores `token` for `origin`; throws, naming the file and never the token, when it cannot. */
  write(origin: string, token: string): Promise<void>;
  /** Removes the entry of `origin` from each store, only while that entry holds `token`. */
  removeIf(origin: string, token: string): Promise<void>;
}

/** The values a token store is built from. */
export interface TokenStoreOptions {
  /** The platform, which picks the keychain tool: `security` on darwin, `secret-tool` on linux. */
  readonly platform: NodeJS.Platform;
  /** The `PATH` the keychain tool is found through, and the only place it is looked for. */
  readonly path: string;
  /** The user's config directory, under which `mintswarm/console-mcp/tokens.json` lives. */
  readonly configDir: string;
  /** How long one keychain tool may run before it is killed; 5000 when unset. */
  readonly timeoutMs?: number;
  /** Writes one stderr line. */
  readonly warn: (line: string) => void;
}

/** The keychain service name, and the label of a `secret-tool` entry. */
const SERVICE = "mintswarm-console-mcp";
const LABEL = "mintswarm console MCP";

/** How long a keychain tool may run, in milliseconds, unless the options say otherwise. */
const DEFAULT_TIMEOUT_MS = 5000;

/** A token the keychain is given: base64url only, so `security -i` cannot split or quote it. */
const BASE64URL = /^[A-Za-z0-9_-]+$/;

/**
 * The user's config directory: `XDG_CONFIG_HOME` when it is set to an absolute path, else `home`'s
 * `.config`.
 */
export function configDirectory(xdgConfigHome: string | undefined, home: string): string {
  return xdgConfigHome !== undefined && xdgConfigHome !== "" && isAbsolute(xdgConfigHome)
    ? xdgConfigHome
    : join(home, ".config");
}

/** The tokens file under `configDir`. */
export function tokensFile(configDir: string): string {
  return join(configDir, "mintswarm", "console-mcp", "tokens.json");
}

/** What one run of a keychain tool came to. */
type Outcome =
  | { readonly kind: "ok"; readonly stdout: string }
  | { readonly kind: "failed" }
  | { readonly kind: "timeout" };

/**
 * Runs `file` with `args`, writes `input` to its stdin and closes it, and kills it once `timeoutMs`
 * runs out. Its stdout is kept for the caller only, and its stderr is dropped.
 */
function run(
  file: string,
  args: readonly string[],
  input: string,
  timeoutMs: number,
): Promise<Outcome> {
  return new Promise((resolve) => {
    let settled = false;
    const chunks: Buffer[] = [];
    const child = spawn(file, args, { stdio: ["pipe", "pipe", "ignore"] });
    const finish = (outcome: Outcome): void => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        resolve(outcome);
      }
    };
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      finish({ kind: "timeout" });
    }, timeoutMs);
    child.stdout.on("data", (chunk: Buffer) => {
      chunks.push(chunk);
    });
    child.on("error", () => {
      finish({ kind: "failed" });
    });
    child.on("close", (status) => {
      finish(
        status === 0
          ? { kind: "ok", stdout: Buffer.concat(chunks).toString("utf8") }
          : { kind: "failed" },
      );
    });
    child.stdin.on("error", () => {
      // A tool that exits before it reads its stdin closes the pipe; its exit status tells.
    });
    child.stdin.end(input);
  });
}

/** The executable `name` in one of `path`'s directories, or undefined when none holds it. */
function findTool(path: string, name: string): string | undefined {
  for (const dir of path.split(delimiter)) {
    if (dir === "" || !isAbsolute(dir)) {
      continue;
    }
    const candidate = join(dir, name);
    try {
      accessSync(candidate, constants.X_OK);
      return candidate;
    } catch {
      // Not here.
    }
  }
  return undefined;
}

/** A keychain, through its command-line tool, with every token on stdin. */
interface Keychain {
  /** Its name in a `warn` line. */
  readonly name: string;
  /** The tool and arguments that store, with the stdin that carries the token. */
  store(origin: string, token: string): { args: string[]; input: string };
  lookup(origin: string): string[];
  remove(origin: string): string[];
}

/** macOS's login keychain through `security`, storing with `security -i` fed on stdin. */
const SECURITY: Keychain = {
  name: "the macOS keychain",
  store: (origin, token) => ({
    args: ["-i"],
    input: `add-generic-password -U -s ${SERVICE} -a ${origin} -w ${token}\n`,
  }),
  lookup: (origin) => ["find-generic-password", "-s", SERVICE, "-a", origin, "-w"],
  remove: (origin) => ["delete-generic-password", "-s", SERVICE, "-a", origin],
};

/** The Secret Service through `secret-tool`, which reads the secret from stdin. */
const SECRET_TOOL: Keychain = {
  name: "the Secret Service",
  store: (origin, token) => ({
    args: ["store", "--label", LABEL, "service", SERVICE, "origin", origin],
    input: token,
  }),
  lookup: (origin) => ["lookup", "service", SERVICE, "origin", origin],
  remove: (origin) => ["clear", "service", SERVICE, "origin", origin],
};

/** The keychain tool of `platform`, by its name and keychain. */
function keychainOf(platform: NodeJS.Platform): { tool: string; keychain: Keychain } | undefined {
  switch (platform) {
    case "darwin":
      return { tool: "security", keychain: SECURITY };
    case "linux":
      return { tool: "secret-tool", keychain: SECRET_TOOL };
    default:
      return undefined;
  }
}

/** The tokens file's entries, by origin. */
type Entries = Record<string, string>;

/** `entries` without the entry of `origin`. */
function without(entries: Entries, origin: string): Entries {
  return Object.fromEntries(Object.entries(entries).filter(([key]) => key !== origin));
}

/** The system error code of `error`, such as `EACCES`, or `failed` when it has none. */
function errorCode(error: unknown): string {
  const code = (error as { code?: unknown } | null)?.code;
  return typeof code === "string" ? code : "failed";
}

/**
 * The 0600 tokens file: one JSON object mapping each plane origin to its token, in a 0700
 * directory, written through a temporary file renamed over it.
 */
class TokensFile {
  constructor(readonly path: string) {}

  /** Its entries, none when it is missing; throws, naming the path and never the content. */
  entries(): Entries {
    let text: string;
    try {
      text = readFileSync(this.path, "utf8");
    } catch (error) {
      if (errorCode(error) === "ENOENT") {
        return {};
      }
      throw new Error(`the tokens file ${this.path} could not be read: ${errorCode(error)}`);
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(text);
    } catch {
      // The parser's message quotes the text, which may hold a token.
      throw new Error(`the tokens file ${this.path} is not JSON`);
    }
    if (
      typeof parsed !== "object" ||
      parsed === null ||
      Array.isArray(parsed) ||
      Object.values(parsed).some((value) => typeof value !== "string")
    ) {
      throw new Error(`the tokens file ${this.path} does not map origins to tokens`);
    }
    return parsed as Entries;
  }

  /** Replaces its entries, and removes it once it holds none; throws, naming the path. */
  save(entries: Entries): void {
    const dir = join(this.path, "..");
    try {
      if (Object.keys(entries).length === 0) {
        rmSync(this.path, { force: true });
        return;
      }
      mkdirSync(dir, { recursive: true, mode: 0o700 });
      const temporary = `${this.path}.${String(process.pid)}.${randomUUID()}.tmp`;
      try {
        writeFileSync(temporary, JSON.stringify(entries), { mode: 0o600, flag: "wx" });
        renameSync(temporary, this.path);
      } catch (error) {
        rmSync(temporary, { force: true });
        throw error;
      }
    } catch (error) {
      throw new Error(`the tokens file ${this.path} could not be written: ${errorCode(error)}`);
    }
  }
}

/**
 * The token store of `options`: the platform's keychain when its tool is on the given `path` and
 * answers in time, else the 0600 tokens file. Reads try the file first, and a keychain write
 * removes the origin's file entry, so a file entry is always this store's latest write. A tokens
 * file that cannot be read or parsed is one `warn` line and counts as empty, so reads go on to the
 * keychain and the next file write replaces it.
 *
 * The store's operations run one at a time in this process, so a removal's lookup and delete never
 * interleave with a write.
 *
 * The keychain lookup and delete, and the file's read-modify-write, are not atomic across
 * processes: another console MCP's write that lands inside a removal or a file update can be lost,
 * which costs it a new login and never exposes a token.
 */
export function createTokenStore(options: TokenStoreOptions): TokenStore {
  const file = new TokensFile(tokensFile(options.configDir));
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const platform = keychainOf(options.platform);

  /** The keychain and its tool's path, or undefined when the tool is not on the path. */
  const keychain = (): { file: string; keychain: Keychain } | undefined => {
    if (platform === undefined) {
      return undefined;
    }
    const found = findTool(options.path, platform.tool);
    return found === undefined ? undefined : { file: found, keychain: platform.keychain };
  };

  /** The keychain's entry for `origin`, or undefined when it has none or does not answer. */
  const lookup = async (origin: string): Promise<string | undefined> => {
    const tool = keychain();
    if (tool === undefined) {
      return undefined;
    }
    const outcome = await run(tool.file, tool.keychain.lookup(origin), "", timeoutMs);
    if (outcome.kind !== "ok") {
      return undefined;
    }
    const token = outcome.stdout.trim();
    return token === "" ? undefined : token;
  };

  /** The file's entries, or none after one `warn` line when it cannot be read or parsed. */
  const entries = (): Entries => {
    try {
      return file.entries();
    } catch (error) {
      options.warn(
        `console-mcp: ${error instanceof Error ? error.message : "the tokens file failed"}, so it counts as empty`,
      );
      return {};
    }
  };

  /** Removes `origin` from the file's entries, if it is there; a failure is one `warn` line. */
  const forget = (origin: string): void => {
    const held = entries();
    if (Object.hasOwn(held, origin)) {
      try {
        file.save(without(held, origin));
      } catch (error) {
        options.warn(
          `console-mcp: ${error instanceof Error ? error.message : "the tokens file failed"}, so its entry stays`,
        );
      }
    }
  };

  /** The tail of this process's store operations, each run once the one before has settled. */
  let tail: Promise<unknown> = Promise.resolve();
  const serial = <T>(operation: () => Promise<T>): Promise<T> => {
    const next = tail.then(operation, operation);
    tail = next.catch(() => undefined);
    return next;
  };

  const read = async (origin: string): Promise<string | undefined> => {
    const held = entries();
    if (Object.hasOwn(held, origin)) {
      return held[origin];
    }
    return lookup(origin);
  };

  const write = async (origin: string, token: string): Promise<void> => {
    const tool = keychain();
    if (tool !== undefined && BASE64URL.test(token)) {
      const { args, input } = tool.keychain.store(origin, token);
      const outcome = await run(tool.file, args, input, timeoutMs);
      if (outcome.kind === "ok") {
        forget(origin);
        return;
      }
      options.warn(
        `console-mcp: ${tool.keychain.name} did not take the session token (${outcome.kind === "timeout" ? "timed out" : "failed"}), so it goes to ${file.path}`,
      );
    } else if (platform !== undefined) {
      options.warn(
        tool === undefined
          ? `console-mcp: ${platform.tool} is not on PATH, so the session token goes to ${file.path}`
          : `console-mcp: the session token is not base64url, so it goes to ${file.path}, not ${platform.keychain.name}`,
      );
    }
    file.save({ ...entries(), [origin]: token });
  };

  const removeIf = async (origin: string, token: string): Promise<void> => {
    if (entries()[origin] === token) {
      forget(origin);
    }
    const tool = keychain();
    if (tool !== undefined && (await lookup(origin)) === token) {
      const outcome = await run(tool.file, tool.keychain.remove(origin), "", timeoutMs);
      if (outcome.kind !== "ok") {
        options.warn(`console-mcp: ${tool.keychain.name} did not remove a refused session token`);
      }
    }
  };

  return {
    read: (origin) => serial(() => read(origin)),
    write: (origin, token) => serial(() => write(origin, token)),
    removeIf: (origin, token) => serial(() => removeIf(origin, token)),
  };
}
