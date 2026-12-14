import { Code } from "@connectrpc/connect";
import { describe, expect, it } from "vitest";
import { codeName } from "../src/errors.js";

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
