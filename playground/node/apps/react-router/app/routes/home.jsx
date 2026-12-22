import { useLoaderData } from 'react-router';

export function loader({ request }) {
  const headers = request.headers;
  return {
    renderedAt: new Date().toISOString(),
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
