/** The longest `return_to` the edge takes, in bytes. */
const MAX_LENGTH = 2048;

/** Where a sign-in returns when the current location is not a `return_to` the edge takes. */
const ROOT = "/";

/** The parts of a location that `return_to` is made of. */
export interface PathLocation {
  readonly pathname: string;
  readonly search: string;
  readonly hash: string;
}

/**
 * The `return_to` of a sign-in started at `location`: its path, query and hash, or `/` when the
 * edge would refuse them. The edge refuses an empty value, one over 2048 bytes, one that does not
 * start with `/` or starts with `//`, any byte outside printable ASCII, a backslash, and a `:`
 * before the first `?` or `#`.
 */
export function returnTo({ pathname, search, hash }: PathLocation): string {
  const value = `${pathname}${search}${hash}`;
  const bytes = new TextEncoder().encode(value);
  const end = value.search(/[?#]/);
  const path = end === -1 ? value : value.slice(0, end);
  const refused =
    value === "" ||
    bytes.length > MAX_LENGTH ||
    !value.startsWith("/") ||
    value.startsWith("//") ||
    bytes.some((byte) => byte < 0x21 || byte > 0x7e) ||
    value.includes("\\") ||
    path.includes(":");
  return refused ? ROOT : value;
}
