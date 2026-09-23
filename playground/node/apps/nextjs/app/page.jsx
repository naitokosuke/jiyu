import { headers } from "next/headers";

// A Server Component: it runs on the server only, and what it returns goes
// into the HTML and into the payload the client reuses, so the timestamp is
// the same string on both sides. Reading a clock the browser would read
// again — `new Date()` inside a Client Component — would be a hydration
// mismatch of the page's own making, and would look like jiyu's doing to
// whoever met it next.
export const dynamic = "force-dynamic";

export default async function Page() {
  const renderedAt = new Date().toISOString();
  // What the dev server was told the request was for. Through jiyu this is
  // the jiyu name and https; without jiyu it is 127.0.0.1:3005 and http.
  // Printing it is how the host check is checked from the page itself.
  const head = await headers();
  const host = head.get("host");
  const proto = head.get("x-forwarded-proto") ?? "(none)";

  return (
    <main>
      <h1>Next.js through jiyu</h1>
      <p>This paragraph is the one to edit when checking HMR.</p>
      <p>Server-rendered at {renderedAt}</p>
      <p>
        host={host} proto={proto}
      </p>
    </main>
  );
}
