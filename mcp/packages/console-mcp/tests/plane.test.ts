import { describe, expect, it } from "vitest";
import { planeUrl } from "../src/plane.js";

describe("planeUrl", () => {
  it.each([
    ["unset", undefined],
    ["empty", ""],
    ["an unexpanded placeholder", "${MSW_PLANE_URL}"],
    ["a URL holding a placeholder", "http://127.0.0.1:8788/${X}"],
    ["an address without a scheme", "127.0.0.1:8788"],
    ["a host and port read as a scheme", "localhost:8788"],
    ["an ftp URL", "ftp://host"],
    ["a relative path", "/relative"],
    ["an http URL without a host", "http://"],
  ])("reads %s as unset", (_, value) => {
    expect(planeUrl(value)).toBeNull();
  });

  it.each(["http://127.0.0.1:8788", "https://plane.example"])("accepts %s", (value) => {
    expect(planeUrl(value)?.href).toBe(new URL(value).href);
  });
});
