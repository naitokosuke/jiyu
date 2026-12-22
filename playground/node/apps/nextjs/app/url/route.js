export const dynamic = "force-dynamic";

export async function GET(request) {
  return Response.json({
    url: request.url,
    nextUrl: request.nextUrl.href,
    host: request.headers.get("host"),
    forwardedProto: request.headers.get("x-forwarded-proto") ?? "(none)",
  });
}
