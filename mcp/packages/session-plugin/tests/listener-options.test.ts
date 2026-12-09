import { describe, expect, it } from "vitest";
import { USAGE, UsageError, parseOptions, silenceMs } from "../listener/options";

const plane = "http://127.0.0.1:8788";

describe("parseOptions", () => {
  it("takes --plane alone, with the default heartbeat and no cursor", () => {
    expect(parseOptions(["--plane", plane])).toEqual({ plane, heartbeatSeconds: 15 });
  });

  it("takes --after and --heartbeat-seconds, in either form", () => {
    expect(parseOptions(["--plane", plane, "--after", "e.1", "--heartbeat-seconds", "5"])).toEqual({
      plane,
      after: "e.1",
      heartbeatSeconds: 5,
    });
    expect(parseOptions([`--plane=${plane}`, "--after=e.2", "--heartbeat-seconds=30"])).toEqual({
      plane,
      after: "e.2",
      heartbeatSeconds: 30,
    });
  });

  it("takes --root, in either form, and reads no runner without it", () => {
    expect(parseOptions(["--plane", plane, "--root", "/checkout"])).toEqual({
      plane,
      root: "/checkout",
      heartbeatSeconds: 15,
    });
    expect(parseOptions([`--plane=${plane}`, "--root=/checkout", "--after=e.3"])).toEqual({
      plane,
      root: "/checkout",
      after: "e.3",
      heartbeatSeconds: 15,
    });
    expect(parseOptions(["--plane", plane])).not.toHaveProperty("root");
  });

  it("refuses a repeated --root and one with no value", () => {
    expect(() => parseOptions(["--plane", plane, "--root", "/a", "--root", "/b"])).toThrow(
      UsageError,
    );
    expect(() => parseOptions(["--plane", plane, "--root"])).toThrow(UsageError);
    expect(() => parseOptions(["--plane", plane, "--root="])).toThrow(UsageError);
  });

  it("names --root in the usage line", () => {
    expect(USAGE).toContain("[--root <dir>]");
  });

  it("refuses a missing --plane", () => {
    expect(() => parseOptions([])).toThrow(UsageError);
    expect(() => parseOptions(["--after", "e.1"])).toThrow(UsageError);
  });

  it("refuses an unknown option, a repeated one and one with no value", () => {
    expect(() => parseOptions(["--plane", plane, "--verbose"])).toThrow(UsageError);
    expect(() => parseOptions(["--plane", plane, "--plane", plane])).toThrow(UsageError);
    expect(() => parseOptions(["--plane"])).toThrow(UsageError);
    expect(() => parseOptions(["--plane", plane, "--after="])).toThrow(UsageError);
  });

  it("refuses a heartbeat below 5 or not a whole number", () => {
    for (const value of ["4", "0", "-5", "5.5", "five", "1e1"]) {
      expect(() => parseOptions(["--plane", plane, "--heartbeat-seconds", value])).toThrow(
        UsageError,
      );
    }
  });
});

describe("silenceMs", () => {
  it("is three heartbeat intervals", () => {
    expect(silenceMs(15)).toBe(45_000);
    expect(silenceMs(5)).toBe(15_000);
  });
});
