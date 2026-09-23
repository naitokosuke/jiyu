// What Next.js thinks the request's own URL is. A page in the App Router
// never sees one, but a Route Handler and middleware do, and code that builds
// an absolute URL — a redirect, a link in a mail, an OG tag — builds it from
// here. SvelteKit hands its app an `http://` URL through jiyu even though the
// browser is on https, so this is the place to find out whether Next.js does
// the same.
export const dynamic = "force-dynamic";

export async function GET(request) {
  return Response.json({
    url: request.url,
    nextUrl: request.nextUrl.href,
    host: request.headers.get("host"),
    forwardedProto: request.headers.get("x-forwarded-proto") ?? "(none)",
  });
}
