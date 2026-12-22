import { Links, Meta, Outlet, Scripts, isRouteErrorResponse, useRouteError } from 'react-router';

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
