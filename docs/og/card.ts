// Runs in workerd: Miniflare gives it the BROWSER binding that void/image renders with
import { html } from "void/html";
import { withRuntimeEnv } from "void/_env";
import { renderOgImage } from "void/image";
import { mono, serif, type Card, type CardRequest } from "./fonts.ts";

// The paper theme's light palette (@ox-content/theme-paper and the default colors)
const ink = "#131a30";
const muted = "#4f607b";
const primary = "#4f6fae";
const border = "#d2dbea";
const stock = "#f9fafc";
const relief = "0 1px 0 rgb(255 255 255 / 0.85), 0 -1px 1px rgb(0 0 0 / 0.16)";
const fiber =
  "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 90 90'%3E%3Cfilter id='p'%3E%3CfeTurbulence type='fractalNoise' baseFrequency='0.9' numOctaves='4' seed='3'/%3E%3C/filter%3E%3Crect width='90' height='90' filter='url(%23p)' opacity='0.24'/%3E%3C/svg%3E";

function titleSize(title: string): number {
  const length = [...title].length;
  if (length <= 14) return 76;
  if (length <= 26) return 66;
  if (length <= 40) return 56;
  return 48;
}

const style = html`<style>
  .sheet {
    position: relative;
    width: 100%;
    height: 100%;
    padding: 72px 88px 64px;
    display: flex;
    flex-direction: column;
    color: ${ink};
    background-color: ${stock};
    background-image: url("${fiber}");
    background-size: 88px 88px;
    background-blend-mode: multiply;
  }
  .sheet::before {
    content: "";
    position: absolute;
    inset: 28px;
    border: 1px solid ${border};
    box-shadow:
      inset 0 1px 0 rgb(255 255 255 / 0.85),
      0 1px 0 rgb(255 255 255 / 0.85);
  }
  .section {
    display: flex;
    align-items: center;
    gap: 20px;
    font-size: 28px;
    font-weight: 600;
    letter-spacing: 0.14em;
    color: ${muted};
  }
  .section::before {
    content: "";
    width: 44px;
    height: 3px;
    background: ${primary};
  }
  .body {
    flex: 1;
    display: flex;
    flex-direction: column;
    justify-content: center;
    gap: 20px;
  }
  h1 {
    margin: 0;
    font-weight: 600;
    line-height: 1.42;
    letter-spacing: 0.01em;
    word-break: auto-phrase;
    text-wrap: balance;
    text-shadow: ${relief};
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    overflow: hidden;
  }
  /* A full-width opening bracket draws in the right half of its square; pull it back by the
     empty half, as the font's halt feature would, which the Google Fonts subsets lack */
  .open {
    margin-inline-start: -0.5em;
  }
  .pad {
    margin-inline-end: 0.5em;
  }
  .home h1 {
    font-size: 148px;
    line-height: 1.1;
    letter-spacing: -0.035em;
  }
  .tagline {
    margin: 0;
    font-size: 38px;
    font-weight: 500;
    line-height: 1.6;
    color: ${muted};
    word-break: auto-phrase;
    text-wrap: balance;
  }
  .foot {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 32px;
    padding-top: 24px;
    border-top: 1px solid ${border};
    box-shadow: inset 0 1px 0 rgb(255 255 255 / 0.85);
    font-family: "${mono}";
    font-size: 26px;
    color: ${muted};
  }
  .brand {
    font-family: "${serif}";
    font-size: 44px;
    font-weight: 600;
    color: ${ink};
    text-shadow: ${relief};
  }
  .sample b {
    font-weight: 400;
    color: ${primary};
  }
</style>`;

// The character before the bracket gives the half back, so only a bracket that starts a line
// moves: if the line breaks there, the margin is left at the end of the line above
function title(text: string) {
  return text
    .split(/(.?[（「『【〔［｛〈《])/u)
    .map((part, i) =>
      i % 2
        ? html`<span class="pad">${part.slice(0, -1)}</span><span class="open">${part.slice(-1)}</span>`
        : part,
    );
}

function render(card: Card) {
  if (card.tagline !== undefined) {
    return html`${style}
      <div class="sheet home">
        <div class="section">${card.section}</div>
        <div class="body">
          <h1>${card.title}</h1>
          <p class="tagline">${card.tagline}</p>
        </div>
        <div class="foot">
          <span class="sample">fix/cart → <b>https://fix-cart.shop.localhost</b></span>
          <span>${card.host}</span>
        </div>
      </div>`;
  }
  return html`${style}
    <div class="sheet">
      <div class="section">${card.section}</div>
      <div class="body">
        <h1 style="font-size: ${titleSize(card.title)}px">${title(card.title)}</h1>
      </div>
      <div class="foot">
        <span class="brand">jiyu</span>
        <span>${card.host}</span>
      </div>
    </div>`;
}

export default {
  async fetch(request: Request, env: unknown): Promise<Response> {
    const { card, fonts } = (await request.json()) as CardRequest;
    // Void's own handlers give void/image the env; this bare worker hands it the BROWSER binding itself
    const png = await withRuntimeEnv(env, () =>
      renderOgImage(render(card), {
        lang: "ja",
        font: serif,
        fonts: fonts.map(({ name, data }) => ({
          name,
          data: Uint8Array.from(atob(data), (c) => c.charCodeAt(0)),
        })),
      }),
    );
    return new Response(png, { headers: { "content-type": "image/png" } });
  },
};
