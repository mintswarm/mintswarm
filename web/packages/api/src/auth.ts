import type {
  AcceptOwnersRequestJson,
  BeginHostConfirmResponseJson,
  GetAcceptedStateResponseJson,
  GetLinkResponseJson,
  GetSessionResponseJson,
  ListProvidersResponseJson,
} from "@gen/es/mintswarm/auth/v1/auth_pb";
import type { ActionKindJson } from "@gen/es/mintswarm/auth/v1/availability_pb";
import { type ClientOptions, ControlApiError, isRecord, openRequest } from "./client";
import { WatchStreamError } from "./watch";

/** The gRPC code `UNAUTHENTICATED`. */
const UNAUTHENTICATED = 16;
/** The gRPC code `PERMISSION_DENIED`. */
const PERMISSION_DENIED = 7;
/** The `ErrorInfo` metadata `state` of a refusal that an open admin window would lift. */
const CONFIRM_STATE = "confirm";

/** The edge's start route, which sends a browser to GitHub to sign in. */
const START_PATH = "/auth/github/start";
/** The oidc providers' start route. */
const OIDC_START_PATH = "/auth/oidc/start";
/** The proxy providers' start route, which signs a browser in from a trusted proxy's header. */
const PROXY_START_PATH = "/auth/proxy/start";

/**
 * What a start route sign-in is for: a login, a GitHub link for the current session, or a fresh
 * sign-in that opens the current session's admin window.
 */
export type StartPurpose = "login" | "link" | "fresh_sign_in";

/** A device poll the person has not finished: the code to enter at GitHub, and when to ask again. */
export interface DevicePending {
  readonly state: "pending";
  readonly userCode: string;
  readonly verificationUri: string;
  readonly intervalSeconds: number;
  readonly expiresInSeconds: number;
}

/** What the edge answers to a device poll: still pending, or signed in with the cookie set. */
export type DevicePoll = DevicePending | { readonly state: "signed_in" };

/** The `AuthService` reads over HTTP, and the HTTP edge's browser routes. */
export interface AuthClient {
  /** `GET /v1/auth/providers`: the login providers the plane serves. */
  listProviders(): Promise<ListProvidersResponseJson>;
  /** `GET /v1/auth/session`: the caller's session. */
  getSession(): Promise<GetSessionResponseJson>;
  /** `GET /v1/auth/link`: the caller's GitHub link, unset when there is none. */
  getLink(): Promise<GetLinkResponseJson>;
  /** `POST /auth/github/device/poll`: polls the web device fallback. */
  pollDevice(): Promise<DevicePoll>;
  /** `POST /auth/logout`: ends the session and clears its cookie. */
  logout(): Promise<void>;
  /** `POST /v1/auth/host-confirmations`: a host confirmation code for `purpose`. */
  beginHostConfirm(purpose: ActionKindJson): Promise<BeginHostConfirmResponseJson>;
  /** `GET /v1/auth/accepted-state`: the accepted states of `repository`, `owner/name`. */
  getAcceptedState(repository: string): Promise<GetAcceptedStateResponseJson>;
  /** `POST /v1/auth/accepted-state/accept`: accepts the owners of a branch's pending head. */
  acceptOwners(request: AcceptOwnersRequestJson): Promise<void>;
  /**
   * The start route's URL for `providerId`, returning to `returnTo` after the sign-in, with
   * `purpose` when it is given.
   */
  startUrl(providerId: string, returnTo: string, purpose?: StartPurpose): string;
  /**
   * The oidc start route's URL for `providerId`, returning to `returnTo` after the sign-in, with
   * `purpose` when it is given.
   */
  oidcStartUrl(providerId: string, returnTo: string, purpose?: StartPurpose): string;
  /**
   * The proxy start route's URL for `providerId`, returning to `returnTo` after the sign-in. It
   * takes only the login purpose.
   */
  proxyStartUrl(providerId: string, returnTo: string): string;
}

/** Reads an edge device poll's answer, or throws when it is neither of its two shapes. */
function readDevicePoll(body: unknown): DevicePoll {
  if (isRecord(body) && body["state"] === "signed_in") {
    return { state: "signed_in" };
  }
  if (isRecord(body) && body["state"] === "pending") {
    const { userCode, verificationUri, intervalSeconds, expiresInSeconds } = body;
    if (
      typeof userCode === "string" &&
      typeof verificationUri === "string" &&
      typeof intervalSeconds === "number" &&
      typeof expiresInSeconds === "number"
    ) {
      return { state: "pending", userCode, verificationUri, intervalSeconds, expiresInSeconds };
    }
  }
  throw new Error("the edge answered the device poll with an unknown shape");
}

/**
 * The auth calls of the web UI. The `AuthService` calls go to the API listener with
 * `x-mintswarm-client`, their POSTs with a JSON body; the device poll and logout go to the HTTP
 * edge without it, which the edge's CORS does not allow. Every call goes through
 * {@link openRequest}, so it sends credentials, and every POST the CSRF header.
 */
export function createAuthClient(options: ClientOptions): AuthClient {
  const edge: ClientOptions = {
    baseUrl: options.baseUrl,
    ...(options.fetch === undefined ? {} : { fetch: options.fetch }),
  };
  const read = async (
    path: string,
    query: Readonly<Record<string, string>> = {},
  ): Promise<unknown> => {
    const response = await openRequest(options, {
      method: "GET",
      path,
      query,
      accept: "application/json",
    });
    const body: unknown = await response.json();
    return body;
  };
  const send = async (path: string, body: unknown): Promise<unknown> => {
    const response = await openRequest(options, {
      method: "POST",
      path,
      accept: "application/json",
      body,
    });
    const answer: unknown = await response.json();
    return answer;
  };
  const post = async (path: string): Promise<unknown> => {
    const response = await openRequest(edge, { method: "POST", path, accept: "application/json" });
    const body: unknown = await response.json().catch(() => undefined);
    return body;
  };
  return {
    listProviders: async () => (await read("/v1/auth/providers")) as ListProvidersResponseJson,
    getSession: async () => (await read("/v1/auth/session")) as GetSessionResponseJson,
    getLink: async () => (await read("/v1/auth/link")) as GetLinkResponseJson,
    pollDevice: async () => readDevicePoll(await post("/auth/github/device/poll")),
    logout: async () => {
      await post("/auth/logout");
    },
    beginHostConfirm: async (purpose) =>
      (await send("/v1/auth/host-confirmations", { purpose })) as BeginHostConfirmResponseJson,
    getAcceptedState: async (repository) =>
      (await read("/v1/auth/accepted-state", { repository })) as GetAcceptedStateResponseJson,
    acceptOwners: async (request) => {
      await send("/v1/auth/accepted-state/accept", request);
    },
    startUrl: (providerId, returnTo, purpose) =>
      `${options.baseUrl}${START_PATH}?provider=${encodeURIComponent(providerId)}` +
      `&return_to=${encodeURIComponent(returnTo)}` +
      (purpose === undefined ? "" : `&purpose=${purpose}`),
    oidcStartUrl: (providerId, returnTo, purpose) =>
      `${options.baseUrl}${OIDC_START_PATH}?provider=${encodeURIComponent(providerId)}` +
      `&return_to=${encodeURIComponent(returnTo)}` +
      (purpose === undefined ? "" : `&purpose=${purpose}`),
    proxyStartUrl: (providerId, returnTo) =>
      `${options.baseUrl}${PROXY_START_PATH}?provider=${encodeURIComponent(providerId)}` +
      `&return_to=${encodeURIComponent(returnTo)}`,
  };
}

/**
 * Whether `error` means the caller has no valid session: a {@link ControlApiError} or a
 * {@link WatchStreamError} with the gRPC code `UNAUTHENTICATED`, or a `ControlApiError` with the
 * HTTP status 401 and no code.
 */
export function isUnauthenticated(error: unknown): boolean {
  if (error instanceof ControlApiError) {
    return error.code === UNAUTHENTICATED || (error.code === undefined && error.status === 401);
  }
  return error instanceof WatchStreamError && error.code === UNAUTHENTICATED;
}

/**
 * Whether `error` is the refusal of an administration action that needs an open admin window: a
 * {@link ControlApiError} with the gRPC code `PERMISSION_DENIED` and the `ErrorInfo` metadata
 * `state` of `confirm`. A fresh sign-in or a host confirmation opens the window.
 */
export function isConfirmRefusal(error: unknown): boolean {
  return (
    error instanceof ControlApiError &&
    error.code === PERMISSION_DENIED &&
    error.state === CONFIRM_STATE
  );
}
