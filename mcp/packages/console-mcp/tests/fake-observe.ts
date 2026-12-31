import { createServer, type Http2Server, type ServerHttp2Session } from "node:http2";
import type { AddressInfo } from "node:net";
import { create, type DescMessage, type Message, type MessageShape } from "@bufbuild/protobuf";
import { Code, ConnectError, type ConnectRouter } from "@connectrpc/connect";
import { connectNodeAdapter } from "@connectrpc/connect-node";
import { ErrorInfoSchema } from "@gen/google/rpc/error_details_pb";
import { AuthService } from "@gen/mintswarm/auth/v1/auth_pb";
import { ActionKind, ActionRefusalSchema } from "@gen/mintswarm/auth/v1/availability_pb";
import { ControlService } from "@gen/mintswarm/control/v1/control_pb";
import { IntakeService } from "@gen/mintswarm/control/v1/intake_pb";
import { ObserveService } from "@gen/mintswarm/control/v1/observe_pb";
import { WatchService } from "@gen/mintswarm/watch/v1/watch_pb";

/** The name of a method of one of the fake's services, such as `listProjects`. */
export type Method =
  | keyof typeof ObserveService.method
  | keyof typeof ControlService.method
  | keyof typeof IntakeService.method
  | keyof typeof WatchService.method
  | "listProviders"
  | "beginLogin"
  | "pollDeviceLogin"
  | "completeLogin"
  | "beginLink"
  | "pollDeviceLink"
  | "getLink"
  | "getSession"
  | "beginFreshSignIn"
  | "pollFreshSignIn"
  | "completeFreshSignIn"
  | "beginHostConfirm"
  | "getAcceptedState"
  | "acceptOwners";

/** A scripted answer to one method: a value, or an error the fake answers with. */
export type Answer = { readonly value: Message } | { readonly error: ConnectError };

/** A scripted answer, or a promise of one the test settles. */
export type Scripted = Answer | Promise<Answer>;

/** One call the fake received. */
export interface RecordedCall {
  readonly method: Method;
  readonly request: Message;
  /** The call's `x-mintswarm-client` header, or null when it had none. */
  readonly client: string | null;
  /** The call's `authorization` header, or null when it had none. */
  readonly authorization: string | null;
}

/** A Control API error as the plane sends it: a code, and an `ErrorInfo` with its reason. */
export function planeError(code: Code, reason: string, message: string): ConnectError {
  return new ConnectError(message, code, undefined, [
    { desc: ErrorInfoSchema, value: { reason, domain: "mintswarm.dev" } },
  ]);
}

/**
 * A refused write as the plane sends it: `code`, `PERMISSION_DENIED` unless set, with an
 * `ErrorInfo` whose reason is `ACTION_REFUSED` and an `ActionRefusal` detail of a comment naming
 * `url`.
 */
export function actionRefused(
  url: string,
  message: string,
  code: Code = Code.PermissionDenied,
): ConnectError {
  return new ConnectError(message, code, undefined, [
    { desc: ErrorInfoSchema, value: { reason: "ACTION_REFUSED", domain: "mintswarm.dev" } },
    { desc: ActionRefusalSchema, value: { action: ActionKind.COMMENT, url } },
  ]);
}

/**
 * The `confirm` refusal of `AcceptOwners` as the plane sends it: `PERMISSION_DENIED` with an
 * `ErrorInfo` whose reason is `ACTION_REFUSED` and whose metadata `state` is `confirm`, and an
 * `ActionRefusal` of `ACTION_KIND_ACCEPT_OWNERS` with no URL.
 */
export function confirmRefused(message: string): ConnectError {
  return new ConnectError(message, Code.PermissionDenied, undefined, [
    {
      desc: ErrorInfoSchema,
      value: { reason: "ACTION_REFUSED", domain: "mintswarm.dev", metadata: { state: "confirm" } },
    },
    { desc: ActionRefusalSchema, value: { action: ActionKind.ACCEPT_OWNERS } },
  ]);
}

/**
 * A scripted plane, `ObserveService`, `ControlService`, `IntakeService`, `WatchService` and these
 * RPCs of `AuthService`: the login and link ones (`ListProviders`, `BeginLogin`,
 * `PollDeviceLogin`, `CompleteLogin`, `BeginLink`, `PollDeviceLink` and `GetLink`) and the
 * administration ones (`GetSession`, `BeginFreshSignIn`, `PollFreshSignIn`,
 * `CompleteFreshSignIn`, `BeginHostConfirm`, `GetAcceptedState` and `AcceptOwners`), on one
 * loopback port, served with `connectNodeAdapter` (gRPC) over `node:http2`. It answers each method with the next answer queued for it, else its standing
 * answer, else an empty response, and records every call with its request, client header and
 * authorization header.
 */
export class FakeObserve {
  /** The calls received since the last `reset`. */
  readonly calls: RecordedCall[] = [];
  /** The standing answers, by method. */
  readonly answers = new Map<Method, Answer>();
  /** The queued answers, by method, each answered once in order before the standing one. */
  readonly queues = new Map<Method, Scripted[]>();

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
    this.queues.clear();
  }

  /** Queues `answers` for `method`, after any already queued. */
  queue(method: Method, ...answers: Scripted[]): void {
    this.queues.set(method, [...(this.queues.get(method) ?? []), ...answers]);
  }

  /** The recorded calls of `method`. */
  callsOf(method: Method): RecordedCall[] {
    return this.calls.filter((call) => call.method === method);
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
    const observe = ObserveService.method;
    const control = ControlService.method;
    router.service(ObserveService, {
      listProjects: (request, context) =>
        this.answer("listProjects", request, context.requestHeader, observe.listProjects.output),
      listItems: (request, context) =>
        this.answer("listItems", request, context.requestHeader, observe.listItems.output),
      getItem: (request, context) =>
        this.answer("getItem", request, context.requestHeader, observe.getItem.output),
      listPulls: (request, context) =>
        this.answer("listPulls", request, context.requestHeader, observe.listPulls.output),
      getPull: (request, context) =>
        this.answer("getPull", request, context.requestHeader, observe.getPull.output),
      listJobs: (request, context) =>
        this.answer("listJobs", request, context.requestHeader, observe.listJobs.output),
      getJob: (request, context) =>
        this.answer("getJob", request, context.requestHeader, observe.getJob.output),
      listStageRuns: (request, context) =>
        this.answer("listStageRuns", request, context.requestHeader, observe.listStageRuns.output),
      getBudget: (request, context) =>
        this.answer("getBudget", request, context.requestHeader, observe.getBudget.output),
      listDirectives: (request, context) =>
        this.answer(
          "listDirectives",
          request,
          context.requestHeader,
          observe.listDirectives.output,
        ),
      listWarnings: (request, context) =>
        this.answer("listWarnings", request, context.requestHeader, observe.listWarnings.output),
      listReviewLog: (request, context) =>
        this.answer("listReviewLog", request, context.requestHeader, observe.listReviewLog.output),
    });
    router.service(WatchService, {
      listWatchEvents: (request, context) =>
        this.answer(
          "listWatchEvents",
          request,
          context.requestHeader,
          WatchService.method.listWatchEvents.output,
        ),
      getWatchEvent: (request, context) =>
        this.answer(
          "getWatchEvent",
          request,
          context.requestHeader,
          WatchService.method.getWatchEvent.output,
        ),
    });
    router.service(ControlService, {
      acknowledgeDirective: (request, context) =>
        this.answer(
          "acknowledgeDirective",
          request,
          context.requestHeader,
          control.acknowledgeDirective.output,
        ),
      renewDirectives: (request, context) =>
        this.answer(
          "renewDirectives",
          request,
          context.requestHeader,
          control.renewDirectives.output,
        ),
      releaseDirective: (request, context) =>
        this.answer(
          "releaseDirective",
          request,
          context.requestHeader,
          control.releaseDirective.output,
        ),
    });
    const auth = AuthService.method;
    router.service(AuthService, {
      listProviders: (request, context) =>
        this.answer("listProviders", request, context.requestHeader, auth.listProviders.output),
      beginLogin: (request, context) =>
        this.answer("beginLogin", request, context.requestHeader, auth.beginLogin.output),
      pollDeviceLogin: (request, context) =>
        this.answer("pollDeviceLogin", request, context.requestHeader, auth.pollDeviceLogin.output),
      completeLogin: (request, context) =>
        this.answer("completeLogin", request, context.requestHeader, auth.completeLogin.output),
      beginLink: (request, context) =>
        this.answer("beginLink", request, context.requestHeader, auth.beginLink.output),
      pollDeviceLink: (request, context) =>
        this.answer("pollDeviceLink", request, context.requestHeader, auth.pollDeviceLink.output),
      getLink: (request, context) =>
        this.answer("getLink", request, context.requestHeader, auth.getLink.output),
      getSession: (request, context) =>
        this.answer("getSession", request, context.requestHeader, auth.getSession.output),
      beginFreshSignIn: (request, context) =>
        this.answer(
          "beginFreshSignIn",
          request,
          context.requestHeader,
          auth.beginFreshSignIn.output,
        ),
      pollFreshSignIn: (request, context) =>
        this.answer("pollFreshSignIn", request, context.requestHeader, auth.pollFreshSignIn.output),
      completeFreshSignIn: (request, context) =>
        this.answer(
          "completeFreshSignIn",
          request,
          context.requestHeader,
          auth.completeFreshSignIn.output,
        ),
      beginHostConfirm: (request, context) =>
        this.answer(
          "beginHostConfirm",
          request,
          context.requestHeader,
          auth.beginHostConfirm.output,
        ),
      getAcceptedState: (request, context) =>
        this.answer(
          "getAcceptedState",
          request,
          context.requestHeader,
          auth.getAcceptedState.output,
        ),
      acceptOwners: (request, context) =>
        this.answer("acceptOwners", request, context.requestHeader, auth.acceptOwners.output),
    });
    const intake = IntakeService.method;
    router.service(IntakeService, {
      draftTicket: (request, context) =>
        this.answer("draftTicket", request, context.requestHeader, intake.draftTicket.output),
      validateTicket: (request, context) =>
        this.answer("validateTicket", request, context.requestHeader, intake.validateTicket.output),
      searchTickets: (request, context) =>
        this.answer("searchTickets", request, context.requestHeader, intake.searchTickets.output),
      submitTicket: (request, context) =>
        this.answer("submitTicket", request, context.requestHeader, intake.submitTicket.output),
    });
  }

  /**
   * Records the call and answers its next queued answer, else its standing one, or an empty
   * `output` when none is scripted.
   */
  private async answer<D extends DescMessage>(
    method: Method,
    request: Message,
    header: Headers,
    output: D,
  ): Promise<MessageShape<D>> {
    this.calls.push({
      method,
      request,
      client: header.get("x-mintswarm-client"),
      authorization: header.get("authorization"),
    });
    const scripted = this.queues.get(method)?.shift() ?? this.answers.get(method);
    if (scripted === undefined) {
      return create(output);
    }
    const settled = await scripted;
    if ("error" in settled) {
      throw settled.error;
    }
    if (settled.value.$typeName !== output.typeName) {
      throw new Error(`${method} is scripted with a ${settled.value.$typeName}`);
    }
    return settled.value as MessageShape<D>;
  }
}
