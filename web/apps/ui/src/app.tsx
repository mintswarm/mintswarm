import type { ClientOptions } from "@mintswarm/api";
import { SessionGate } from "./session";

/** The API listener on the page's own origin, behind the reverse proxy that serves the UI. */
const SAME_ORIGIN: ClientOptions = { baseUrl: "", clientName: "web" };

export function App({ options = SAME_ORIGIN }: { readonly options?: ClientOptions }) {
  return (
    <>
      <h1>mintswarm</h1>
      <SessionGate options={options} />
    </>
  );
}
