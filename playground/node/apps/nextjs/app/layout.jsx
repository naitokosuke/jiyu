// The App Router refuses to render without a root layout, and this is the
// smallest one that is still valid HTML.
export const metadata = { title: "Next.js through jiyu" };

export default function RootLayout({ children }) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
