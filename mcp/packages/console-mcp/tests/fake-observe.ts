import { createServer, type Http2Server, type ServerHttp2Session } from "node:http2";
import type { AddressInfo } from "node:net";
import { create, type DescMessage, type Message, type MessageShape } from "@bufbuild/protobuf";
import { Code, ConnectError, type ConnectRouter } from "@connectrpc/connect";
import { connectNodeAdapter } from "@connectrpc/connect-node";
import { ErrorInfoSchema } from "@gen/google/rpc/error_details_pb";
import { ObserveService } from "@gen/mintswarm/control/v1/observe_pb";

/** The name of an `ObserveService` method, such as `listProjects`. */
export type Method = keyof typeof ObserveService.method;

/** A scripted answer to one method: a value, or an error the fake answers with. */
export type Scripted = { readonly value: Message } | { readonly error: ConnectError };

/** One call the fake received. */
export interface RecordedCall {
  readonly method: Method;
  readonly request: Message;
}

/** A Control API error as the plane sends it: a code, and an `ErrorInfo` with its reason. */
export function planeError(code: Code, reason: string, message: string): ConnectError {
  return new ConnectError(message, code, undefined, [
    { desc: ErrorInfoSchema, value: { reason, domain: "mintswarm.dev" } },
  ]);
}

/**
 * A scripted `ObserveService` on a loopback port, served with `connectNodeAdapter` (gRPC) over
 * `node:http2`. It answers each method with its scripted answer, an empty response when none is
 * scripted, and records every call with its request.
 */
export class FakeObserve {
  /** The calls received since the last `reset`. */
  readonly calls: RecordedCall[] = [];
  /** The answers, by method. */
  readonly answers = new Map<Method, Scripted>();

  private server: Http2Server | undefined;
  private readonly sessions = new Set<ServerHttp2Session>();
  private port = 0;

  /** The fake's address, `http://127.0.0.1:<port>`, once it serves. */
  get url(): URL {
    return new URL(`http://127.0.0.1:${String(this.port)}`);
  }

  /** Forgets the answers and the recorded calls. */
  reset(): void {
    this.calls.length = 0;
    this.answers.clear();
  }

  /** Starts serving on a free loopback port. */
  async start(): Promise<void> {
    if (this.server !== undefined) {
      throw new Error("the fake ObserveService is already serving");
    }
    const server = createServer(
      connectNodeAdapter({
        grpc: true,
        grpcWeb: false,
        connect: false,
        routes: (router) => {
          this.routes(router);
        },
      }),
    );
    server.on("session", (session) => {
      this.sessions.add(session);
      session.on("close", () => {
        this.sessions.delete(session);
      });
    });
    this.server = server;
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", () => {
        server.off("error", reject);
        resolve();
      });
    });
    this.port = (server.address() as AddressInfo).port;
  }

  /** Destroys every open session and stops serving. */
  async close(): Promise<void> {
    const server = this.server;
    if (server === undefined) {
      return;
    }
    this.server = undefined;
    for (const session of this.sessions) {
      session.destroy();
    }
    await new Promise<void>((resolve, reject) => {
      server.close((error) => {
        if (error === undefined) {
          resolve();
        } else {
          reject(error);
        }
      });
    });
  }

  private routes(router: ConnectRouter): void {
    const methods = ObserveService.method;
    router.service(ObserveService, {
      listProjects: (request) => this.answer("listProjects", request, methods.listProjects.output),
      listItems: (request) => this.answer("listItems", request, methods.listItems.output),
      getItem: (request) => this.answer("getItem", request, methods.getItem.output),
      listPulls: (request) => this.answer("listPulls", request, methods.listPulls.output),
      getPull: (request) => this.answer("getPull", request, methods.getPull.output),
      listJobs: (request) => this.answer("listJobs", request, methods.listJobs.output),
      getJob: (request) => this.answer("getJob", request, methods.getJob.output),
      listStageRuns: (request) =>
        this.answer("listStageRuns", request, methods.listStageRuns.output),
    });
  }

  /** Records the call and answers its script, or an empty `output` when none is scripted. */
  private answer<D extends DescMessage>(
    method: Method,
    request: Message,
    output: D,
  ): MessageShape<D> {
    this.calls.push({ method, request });
    const scripted = this.answers.get(method);
    if (scripted === undefined) {
      return create(output);
    }
    if ("error" in scripted) {
      throw scripted.error;
    }
    if (scripted.value.$typeName !== output.typeName) {
      throw new Error(`${method} is scripted with a ${scripted.value.$typeName}`);
    }
    return scripted.value as MessageShape<D>;
  }
}
