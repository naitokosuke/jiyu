import { headers } from "next/headers";

export const dynamic = "force-dynamic";

export default async function Page() {
  const renderedAt = new Date().toISOString();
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
