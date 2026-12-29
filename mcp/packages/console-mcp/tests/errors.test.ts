import { Code, ConnectError } from "@connectrpc/connect";
import { ErrorInfoSchema } from "@gen/google/rpc/error_details_pb";
import { ActionRefusalSchema } from "@gen/mintswarm/auth/v1/availability_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { codeName } from "../src/errors.js";
import { actionRefused, FakeObserve } from "./fake-observe.js";
import { startSession, temporaryRoot, type Session } from "./harness.js";

describe("codeName", () => {
  it.each([
    [Code.Canceled, "CANCELLED"],
    [Code.Unknown, "UNKNOWN"],
    [Code.InvalidArgument, "INVALID_ARGUMENT"],
    [Code.DeadlineExceeded, "DEADLINE_EXCEEDED"],
    [Code.NotFound, "NOT_FOUND"],
    [Code.AlreadyExists, "ALREADY_EXISTS"],
    [Code.PermissionDenied, "PERMISSION_DENIED"],
    [Code.ResourceExhausted, "RESOURCE_EXHAUSTED"],
    [Code.FailedPrecondition, "FAILED_PRECONDITION"],
    [Code.Aborted, "ABORTED"],
    [Code.OutOfRange, "OUT_OF_RANGE"],
    [Code.Unimplemented, "UNIMPLEMENTED"],
    [Code.Internal, "INTERNAL"],
    [Code.Unavailable, "UNAVAILABLE"],
    [Code.DataLoss, "DATA_LOSS"],
    [Code.Unauthenticated, "UNAUTHENTICATED"],
  ])("names code %i %s", (code, name) => {
    expect(codeName(code)).toBe(name);
  });
});

/** The fallback URL the refusals name. */
const URL_FALLBACK = "https://github.com/mintswarm/mintswarm/issues/673";

/** A `PERMISSION_DENIED` status with an `ErrorInfo` of `reason` and an `ActionRefusal` of `url`. */
function refusedWith(reason: string, url: string | undefined): ConnectError {
  return new ConnectError("the write was refused", Code.PermissionDenied, undefined, [
    { desc: ErrorInfoSchema, value: { reason, domain: "mintswarm.dev" } },
    ...(url === undefined ? [] : [{ desc: ActionRefusalSchema, value: { url } }]),
  ]);
}

describe("the refusal line", { timeout: 30_000 }, () => {
  const fake = new FakeObserve();
  let session: Session | undefined;

  /** The line `get_item` answers when the plane answers `error`. */
  async function line(error: ConnectError): Promise<{ isError: boolean; text: string }> {
    fake.answers.set("getItem", { error });
    const on = session;
    if (on === undefined) {
      throw new Error("the session has not started");
    }
    return on.call("get_item", { project: "mintswarm", number: 673 });
  }

  beforeAll(async () => {
    await fake.start();
    session = await startSession({ fake, root: temporaryRoot() });
  });

  afterAll(async () => {
    await session?.close();
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
  });

  it("ends a refused write's line with its fallback URL", async () => {
    expect(await line(actionRefused(URL_FALLBACK, "the role does not allow it"))).toEqual({
      isError: true,
      text: `PERMISSION_DENIED: ACTION_REFUSED: the role does not allow it; fallback URL ${URL_FALLBACK}`,
    });
  });

  it.each([
    ["ACTION_REFUSED without the detail", refusedWith("ACTION_REFUSED", undefined)],
    ["a detail with an empty url", refusedWith("ACTION_REFUSED", "")],
    ["a detail beside another reason", refusedWith("NOT_A_REVIEWER", URL_FALLBACK)],
  ])("keeps the line of %s", async (_name, error) => {
    const result = await line(error);
    expect(result.isError).toBe(true);
    expect(result.text).toMatch(/^PERMISSION_DENIED: [A-Z_]+: the write was refused$/);
  });

  it("keeps the line of ACTION_REFUSED with the detail under another code", async () => {
    expect(await line(actionRefused(URL_FALLBACK, "not now", Code.FailedPrecondition))).toEqual({
      isError: true,
      text: "FAILED_PRECONDITION: ACTION_REFUSED: not now",
    });
  });
});
