import { Links, Meta, Outlet, Scripts, isRouteErrorResponse, useRouteError } from 'react-router';

// The document React Router renders around every route. This is the smallest
// one that still hydrates: without <Scripts /> the page would arrive as HTML
// and stop there, and an HMR check on a page with no client would prove
// nothing.
export default function Root() {
  return (
    <html lang="en">
      <head>
        <meta charSet="utf-8" />
        <title>React Router through jiyu</title>
        <Meta />
        <Links />
      </head>
      <body>
        <Outlet />
        <Scripts />
      </body>
    </html>
  );
}

// Without this, anything that is not a route — a browser asking for
// /favicon.ico, say — reaches the console as an unhandled error with a stack
// trace, which in a fixture for reading logs is noise over the thing being
// read.
export function ErrorBoundary() {
  const error = useRouteError();
  const message = isRouteErrorResponse(error) ? `${error.status} ${error.statusText}` : 'Error';
  return (
    <html lang="en">
      <head>
        <meta charSet="utf-8" />
        <title>{message}</title>
      </head>
      <body>
        <main>
          <h1>{message}</h1>
        </main>
      </body>
    </html>
  );
}
