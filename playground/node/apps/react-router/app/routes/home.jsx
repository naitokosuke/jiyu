import { useLoaderData } from 'react-router';

// Runs on the server only. React Router sends what it returns to the browser
// alongside the HTML and hydration reuses that copy, so the value is the same
// on both sides. Reading something the two sides disagree about — the clock
// as the browser sees it, say — would be a hydration mismatch of the page's
// own making, and would look like jiyu's doing to whoever met it next.
export function loader({ request }) {
  const headers = request.headers;
  return {
    renderedAt: new Date().toISOString(),
    // What the dev server was told the request was for. Through jiyu the
    // host is the jiyu name; `url` is what the app itself would build an
    // absolute URL from, which is the thing SvelteKit got wrong.
    host: headers.get('host'),
    proto: headers.get('x-forwarded-proto') ?? '(none)',
    url: request.url,
  };
}

export default function Home() {
  const data = useLoaderData();
  return (
    <main>
      <h1>React Router through jiyu</h1>
      <p>This paragraph is the one to edit when checking HMR.</p>
      <p>Server-rendered at {data.renderedAt}</p>
      <p>
        host={data.host} proto={data.proto} url={data.url}
      </p>
    </main>
  );
}
