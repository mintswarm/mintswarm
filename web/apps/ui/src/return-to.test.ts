import { describe, expect, it } from "vitest";
import { returnTo } from "./return-to";

/** A location of `pathname`, `search` and `hash`. */
function at(pathname: string, search = "", hash = "") {
  return { pathname, search, hash };
}

describe("returnTo", () => {
  it("gives a plain path as it stands", () => {
    expect(returnTo(at("/items"))).toBe("/items");
  });

  it("keeps the query and the hash", () => {
    expect(returnTo(at("/items", "?state=open", "#top"))).toBe("/items?state=open#top");
  });

  it("keeps a colon after the query starts", () => {
    expect(returnTo(at("/a", "?x=b:c"))).toBe("/a?x=b:c");
  });

  it("falls back to / for a network path", () => {
    expect(returnTo(at("//evil"))).toBe("/");
  });

  it("falls back to / for a colon in the path", () => {
    expect(returnTo(at("/a:b"))).toBe("/");
  });

  it("falls back to / for a character outside ASCII", () => {
    expect(returnTo(at("/items", "", "#café"))).toBe("/");
  });

  it("falls back to / for a backslash, a space or an empty location", () => {
    expect(returnTo(at("/a\\b"))).toBe("/");
    expect(returnTo(at("/a b"))).toBe("/");
    expect(returnTo(at(""))).toBe("/");
  });

  it("falls back to / for a path over 2048 bytes", () => {
    expect(returnTo(at(`/${"a".repeat(2047)}`))).toBe(`/${"a".repeat(2047)}`);
    expect(returnTo(at(`/${"a".repeat(2048)}`))).toBe("/");
  });
});
