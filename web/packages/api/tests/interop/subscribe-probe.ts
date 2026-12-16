// Subscribes to a served plane and writes what it gets to stdout, one JSON line each, for
// crates/server/tests/web_api_subscribe.rs.
//
//   node subscribe-probe.mjs BASE_URL KIND...
//
// A message is {"response": ...}. The error that ends the stream is {"error": {"code", "message"}},
// with the numeric gRPC code, and exit status 1.
import process from "node:process";
import { subscribe, WatchStreamError } from "../../src/index";

const [baseUrl = "", ...kinds] = process.argv.slice(2);

function write(line: unknown): void {
  process.stdout.write(`${JSON.stringify(line)}\n`);
}

try {
  for await (const response of subscribe({ baseUrl, kinds })) {
    write({ response });
  }
} catch (error: unknown) {
  if (!(error instanceof WatchStreamError)) {
    throw error;
  }
  write({ error: { code: error.code, message: error.message } });
  process.exitCode = 1;
}
