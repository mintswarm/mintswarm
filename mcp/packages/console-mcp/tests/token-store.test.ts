import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { describe, expect, it, vi } from "vitest";
import {
  configDirectory,
  createTokenStore,
  tokensFile,
  type TokenStore,
} from "../src/token-store.js";
import { FakeKeychain, temporaryRoot } from "./harness.js";

const ORIGIN = "http://127.0.0.1:4100";
const OTHER_ORIGIN = "https://plane.example";
const TOKEN_A = "tokenAAAA_aaaa-0001";
const TOKEN_B = "tokenBBBB_bbbb-0002";

/** A store over fake keychain tools, its file, fakes and every line it warned. */
interface Fixture {
  readonly store: TokenStore;
  readonly file: string;
  readonly fakes: FakeKeychain;
  readonly warned: string[];
}

/** A store on `platform`, its tools only the fakes, under a fresh root. */
function fixture(platform: NodeJS.Platform, timeoutMs = 5000): Fixture {
  const root = temporaryRoot();
  const fakes = new FakeKeychain(join(root, "bin"), join(root, "keychain"));
  const warned: string[] = [];
  const configDir = join(root, "config");
  const store = createTokenStore({
    platform,
    path: fakes.bin,
    configDir,
    timeoutMs,
    warn: (line) => warned.push(line),
  });
  return { store, file: tokensFile(configDir), fakes, warned };
}

/** The tokens file's entries. */
function fileEntries(file: string): Record<string, string> {
  return JSON.parse(readFileSync(file, "utf8")) as Record<string, string>;
}

/** Fails when any recorded argv, warned line or the thrown messages hold `token`. */
function expectNoLeak(at: Fixture, token: string, thrown: readonly string[] = []): void {
  for (const call of at.fakes.calls()) {
    expect(call.argv.join(" ")).not.toContain(token);
  }
  for (const line of [...at.warned, ...thrown]) {
    expect(line).not.toContain(token);
  }
}

describe("the token store", { timeout: 30_000 }, () => {
  it("configDirectory takes an absolute XDG_CONFIG_HOME, else the home's .config", () => {
    expect(configDirectory("/x/config", "/home/me")).toBe("/x/config");
    expect(configDirectory("", "/home/me")).toBe(join("/home/me", ".config"));
    expect(configDirectory("relative", "/home/me")).toBe(join("/home/me", ".config"));
    expect(configDirectory(undefined, "/home/me")).toBe(join("/home/me", ".config"));
  });

  it("macOS: security -i gets the token on stdin and never in argv", async () => {
    const at = fixture("darwin");
    await at.store.write(ORIGIN, TOKEN_A);
    expect(at.fakes.entry(ORIGIN)).toBe(TOKEN_A);
    expect(await at.store.read(ORIGIN)).toBe(TOKEN_A);
    const writes = at.fakes.calls().filter((call) => call.argv[0] === "-i");
    expect(writes).toHaveLength(1);
    expect(writes[0]?.stdin).toContain(`-w ${TOKEN_A}`);
    expect(existsSync(at.file)).toBe(false);
    expect(at.warned).toEqual([]);
    expectNoLeak(at, TOKEN_A);
  });

  it("Linux: secret-tool's stdin is exactly the token, and a lookup's newline is trimmed", async () => {
    const at = fixture("linux");
    await at.store.write(ORIGIN, TOKEN_A);
    const stores = at.fakes.calls().filter((call) => call.argv[0] === "store");
    expect(stores.map((call) => call.stdin)).toEqual([TOKEN_A]);
    expect(stores[0]?.argv).toEqual([
      "store",
      "--label",
      "mintswarm console MCP",
      "service",
      "mintswarm-console-mcp",
      "origin",
      ORIGIN,
    ]);
    expect(await at.store.read(ORIGIN)).toBe(TOKEN_A);
    expectNoLeak(at, TOKEN_A);
  });

  it("a failing secret-tool falls back to the 0600 file in a 0700 directory", async () => {
    const at = fixture("linux");
    at.fakes.fail(true);
    await at.store.write(ORIGIN, TOKEN_A);
    expect(fileEntries(at.file)).toEqual({ [ORIGIN]: TOKEN_A });
    expect(statSync(at.file).mode & 0o777).toBe(0o600);
    expect(statSync(dirname(at.file)).mode & 0o777).toBe(0o700);
    expect(at.warned).toHaveLength(1);
    expect(at.warned[0]).toContain(at.file);
    expect(await at.store.read(ORIGIN)).toBe(TOKEN_A);
    expectNoLeak(at, TOKEN_A);
  });

  it("a tool past its limit is killed: its read is no entry and its write lands in the file", async () => {
    const at = fixture("darwin", 3000);
    at.fakes.sleep(true);
    const started = Date.now();
    expect(await at.store.read(ORIGIN)).toBeUndefined();
    await at.store.write(ORIGIN, TOKEN_A);
    expect(Date.now() - started).toBeLessThan(10_000);
    expect(fileEntries(at.file)).toEqual({ [ORIGIN]: TOKEN_A });
    expect(at.warned).toHaveLength(1);
    expect(at.warned[0]).toContain("timed out");
    expectNoLeak(at, TOKEN_A);
  });

  it("a keychain write after a file write clears the file entry and the emptied file", async () => {
    const at = fixture("linux");
    at.fakes.fail(true);
    await at.store.write(ORIGIN, TOKEN_A);
    expect(existsSync(at.file)).toBe(true);
    at.fakes.fail(false);
    await at.store.write(ORIGIN, TOKEN_B);
    expect(existsSync(at.file)).toBe(false);
    expect(at.fakes.entry(ORIGIN)).toBe(TOKEN_B);
    expect(await at.store.read(ORIGIN)).toBe(TOKEN_B);
  });

  it("reads the file first: a timed-out write of B after a keychain write of A reads back B", async () => {
    const at = fixture("darwin", 3000);
    await at.store.write(ORIGIN, TOKEN_A);
    at.fakes.sleep(true);
    await at.store.write(ORIGIN, TOKEN_B);
    at.fakes.sleep(false);
    expect(at.fakes.entry(ORIGIN)).toBe(TOKEN_A);
    expect(await at.store.read(ORIGIN)).toBe(TOKEN_B);
  });

  it("removeIf keeps a different token in either store", async () => {
    const at = fixture("linux");
    await at.store.write(ORIGIN, TOKEN_B);
    at.fakes.fail(true);
    await at.store.write(OTHER_ORIGIN, TOKEN_B);
    at.fakes.fail(false);
    await at.store.removeIf(ORIGIN, TOKEN_A);
    await at.store.removeIf(OTHER_ORIGIN, TOKEN_A);
    expect(at.fakes.entry(ORIGIN)).toBe(TOKEN_B);
    expect(fileEntries(at.file)).toEqual({ [OTHER_ORIGIN]: TOKEN_B });
    expect(at.fakes.calls().some((call) => call.argv[0] === "clear")).toBe(false);
  });

  it("removeIf clears its token from both stores", async () => {
    const at = fixture("darwin");
    await at.store.write(ORIGIN, TOKEN_A);
    at.fakes.fail(true);
    await at.store.write(OTHER_ORIGIN, TOKEN_A);
    at.fakes.fail(false);
    // The file entry of OTHER_ORIGIN and the keychain entry of ORIGIN both hold A.
    await at.store.removeIf(ORIGIN, TOKEN_A);
    await at.store.removeIf(OTHER_ORIGIN, TOKEN_A);
    expect(at.fakes.entry(ORIGIN)).toBeUndefined();
    expect(existsSync(at.file)).toBe(false);
    expect(await at.store.read(ORIGIN)).toBeUndefined();
    expect(await at.store.read(OTHER_ORIGIN)).toBeUndefined();
    expectNoLeak(at, TOKEN_A);
  });

  it("two origins keep two tokens", async () => {
    const at = fixture("aix");
    await at.store.write(ORIGIN, TOKEN_A);
    await at.store.write(OTHER_ORIGIN, TOKEN_B);
    expect(await at.store.read(ORIGIN)).toBe(TOKEN_A);
    expect(await at.store.read(OTHER_ORIGIN)).toBe(TOKEN_B);
    expect(fileEntries(at.file)).toEqual({ [ORIGIN]: TOKEN_A, [OTHER_ORIGIN]: TOKEN_B });
    expect(at.fakes.calls()).toEqual([]);
  });

  it("a token outside base64url never reaches the keychain", async () => {
    const at = fixture("darwin");
    const odd = "token with spaces";
    await at.store.write(ORIGIN, odd);
    expect(at.fakes.calls()).toEqual([]);
    expect(fileEntries(at.file)).toEqual({ [ORIGIN]: odd });
    expectNoLeak(at, odd);
  });

  it("a missing tool falls back to the file with one line", async () => {
    const root = temporaryRoot();
    const warned: string[] = [];
    const store = createTokenStore({
      platform: "linux",
      path: join(root, "nothing-here"),
      configDir: join(root, "config"),
      warn: (line) => warned.push(line),
    });
    await store.write(ORIGIN, TOKEN_A);
    expect(await store.read(ORIGIN)).toBe(TOKEN_A);
    expect(warned).toHaveLength(1);
    expect(warned[0]).toContain("secret-tool");
    expect(warned[0]).not.toContain(TOKEN_A);
  });

  it("a failed file write throws a message naming the path, never the token", async () => {
    const root = temporaryRoot();
    // The config directory is a file, so nothing can be made under it.
    const blocker = join(root, "config");
    writeFileSync(blocker, "");
    const store = createTokenStore({
      platform: "aix",
      path: "",
      configDir: blocker,
      warn: () => undefined,
    });
    const thrown = await store.write(ORIGIN, TOKEN_A).then(
      () => "",
      (error: unknown) => (error instanceof Error ? error.message : String(error)),
    );
    expect(thrown).toContain(tokensFile(blocker));
    expect(thrown).not.toContain(TOKEN_A);
  });

  it("a tokens file that is not JSON counts as empty, with one line that does not quote it", async () => {
    const at = fixture("aix");
    await at.store.write(ORIGIN, TOKEN_A);
    writeFileSync(at.file, `{"${ORIGIN}": "${TOKEN_A}"`);
    expect(await at.store.read(ORIGIN)).toBeUndefined();
    expect(at.warned).toHaveLength(1);
    expect(at.warned[0]).toContain(at.file);
    await at.store.write(ORIGIN, TOKEN_B);
    expect(fileEntries(at.file)).toEqual({ [ORIGIN]: TOKEN_B });
    expectNoLeak(at, TOKEN_A);
  });

  it("a corrupt tokens file neither fails a keychain write nor hides the keychain's entry", async () => {
    const at = fixture("darwin");
    at.fakes.fail(true);
    await at.store.write(ORIGIN, TOKEN_A);
    at.fakes.fail(false);
    writeFileSync(at.file, "{");
    await at.store.write(ORIGIN, TOKEN_B);
    expect(at.fakes.entry(ORIGIN)).toBe(TOKEN_B);
    expect(await at.store.read(ORIGIN)).toBe(TOKEN_B);
    await at.store.removeIf(ORIGIN, TOKEN_B);
    expect(at.fakes.entry(ORIGIN)).toBeUndefined();
    expect(at.warned.slice(1).every((line) => line.includes(at.file))).toBe(true);
    expectNoLeak(at, TOKEN_A);
    expectNoLeak(at, TOKEN_B);
  });

  it("runs one operation at a time: a write waits for a removal's held lookup", async () => {
    const at = fixture("darwin");
    await at.store.write(ORIGIN, TOKEN_A);
    at.fakes.holdLookups();
    const removal = at.store.removeIf(ORIGIN, TOKEN_A);
    await vi.waitFor(() => {
      expect(at.fakes.heldLookup()).toBe(true);
    });
    const write = at.store.write(ORIGIN, TOKEN_B);
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(at.fakes.entry(ORIGIN)).toBe(TOKEN_A);
    at.fakes.releaseLookups();
    await removal;
    await write;
    expect(at.fakes.entry(ORIGIN)).toBe(TOKEN_B);
  });
});
