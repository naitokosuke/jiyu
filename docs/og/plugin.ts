// Draws an Open Graph image for every page ox-content wrote, with void/image, and points the page's meta tags at it
import { createHash } from "node:crypto";
import { mkdir, readdir, readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { Plugin } from "vite-plus";
import { build } from "vite-plus/pack";
import { mono, serif, type Card, type CardRequest } from "./fonts.ts";

interface Options {
  outDir: string;
  siteUrl: string;
  siteName: string;
}

interface Page {
  file: string;
  html: string;
  image: string;
  card: Card;
  description: string;
}

const root = import.meta.dirname;
const cacheDir = path.join(root, "../node_modules/.cache/og");

// The Miniflare that Void renders images with locally, which also gives the worker its BROWSER binding
interface Miniflare {
  dispatchFetch(url: string, init: RequestInit): Promise<Response>;
  dispose(): Promise<void>;
}
async function loadMiniflare() {
  const fromVoid = createRequire(fileURLToPath(import.meta.resolve("void")));
  return import(fromVoid.resolve("miniflare"));
}

export function defaultOgImage(siteUrl: string): string {
  return `${siteUrl}/og/index.png`;
}

export function ogImages(options: Options): Plugin {
  return {
    name: "jiyu-og-images",
    apply: "build",
    // ox-content writes the pages in its own closeBundle
    closeBundle: {
      order: "post",
      sequential: true,
      async handler() {
        const pages = await readPages(options);
        const worker = await bundleWorker();
        const { Miniflare, convertV4MiniflareOptions } = await loadMiniflare();
        const mf: Miniflare = new Miniflare(
          convertV4MiniflareOptions({
            modules: true,
            script: worker,
            compatibilityDate: "2026-11-01",
            compatibilityFlags: ["nodejs_compat"],
            browserRendering: { binding: "BROWSER" },
          }),
        );
        try {
          let next = 0;
          const draw = async () => {
            for (let page = pages[next++]; page; page = pages[next++]) {
              await drawImage(mf, worker, page, options.outDir);
            }
          };
          await Promise.all(Array.from({ length: 4 }, draw));
        } finally {
          await mf.dispose();
        }
        await Promise.all(pages.map((page) => writeFile(page.file, withMeta(page, options))));
        console.log(`[jiyu-og] Drew ${pages.length} Open Graph images`);
      },
    },
  };
}

async function readPages({ outDir, siteUrl, siteName }: Options): Promise<Page[]> {
  const files = (await readdir(outDir, { recursive: true }))
    .filter((file) => path.basename(file) === "index.html")
    .sort();
  const titles = new Map<string, string>();
  const htmls = new Map<string, string>();
  for (const file of files) {
    const html = await readFile(path.join(outDir, file), "utf8");
    htmls.set(file, html);
    titles.set(file, pageTitle(html, siteName));
  }
  const lead = leadParagraph(htmls.get("index.html") ?? "") ?? "";
  // The home card carries only the first sentence of the lead
  const tagline = text(lead.split("\n")[0]);
  const host = new URL(siteUrl).host;
  return files.map((file) => {
    const html = htmls.get(file)!;
    const dir = path.dirname(file);
    const home = dir === ".";
    const [top, slug] = dir.split(path.sep);
    const sectionTitle = titles.get(path.join(top, "README", "index.html"));
    const adr = top === "adr" && /^\d{4}(?=-)/.exec(slug ?? "")?.[0];
    const section =
      sectionTitle && slug !== "README"
        ? [sectionTitle.replace(/^jiyu\s+/, ""), adr && `ADR ${adr}`].filter(Boolean).join(" · ")
        : `${siteName} ドキュメント`;
    return {
      file: path.join(outDir, file),
      html,
      image: home ? "index.png" : `${dir.split(path.sep).join("/")}.png`,
      card: {
        title: home ? siteName : titles.get(file)!,
        section,
        host,
        tagline: home ? tagline : undefined,
      },
      description:
        leadParagraph(html) ??
        /<h2 id="決定">決定<\/h2>\s*<p>([\s\S]*?)<\/p>/.exec(html)?.[1] ??
        lead,
    };
  });
}

function pageTitle(html: string, siteName: string): string {
  const title = /<title>([\s\S]*?)<\/title>/.exec(html)?.[1] ?? siteName;
  return decode(title).replace(` - ${siteName}`, "");
}

function leadParagraph(html: string): string | undefined {
  return /<\/h1>\s*<p>([\s\S]*?)<\/p>/.exec(html)?.[1];
}

function text(html: string): string {
  const plain = decode(html.replace(/<[^>]+>/g, ""))
    .replace(/\s+/g, " ")
    .trim();
  return [...plain].length > 120 ? `${[...plain].slice(0, 119).join("")}…` : plain;
}

function decode(html: string): string {
  return html
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&amp;/g, "&");
}

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

async function bundleWorker(): Promise<string> {
  const outDir = path.join(cacheDir, "worker");
  await build({
    config: false,
    entry: { card: path.join(root, "card.ts") },
    outDir,
    format: "esm",
    platform: "browser",
    dts: false,
    clean: true,
    logLevel: "warn",
    deps: { alwaysBundle: [/^(?!node:|cloudflare:)/], neverBundle: [/^node:/, /^cloudflare:/] },
    outputOptions: { codeSplitting: false },
    outExtensions: () => ({ js: ".js" }),
  });
  return readFile(path.join(outDir, "card.js"), "utf8");
}

async function drawImage(mf: Miniflare, worker: string, page: Page, outDir: string) {
  const key = createHash("sha256").update(worker).update(JSON.stringify(page.card)).digest("hex");
  const cached = path.join(cacheDir, `${key}.png`);
  let png = await readFile(cached).catch(() => undefined);
  if (!png) {
    const { title, section, tagline = "" } = page.card;
    const request: CardRequest = {
      card: page.card,
      fonts: [
        {
          name: serif,
          data: await font("Noto+Serif+JP:wght@500..700", `${title}${section}${tagline}jiyu`),
        },
        { name: mono, data: await font("IBM+Plex+Mono", `${ascii}→`) },
      ],
    };
    const response = await mf.dispatchFetch("http://og.localhost/", {
      method: "POST",
      body: JSON.stringify(request),
    });
    if (!response.ok) {
      throw new Error(`[jiyu-og] ${page.image}: ${response.status} ${await response.text()}`);
    }
    png = Buffer.from(await response.arrayBuffer());
    await writeFile(cached, png);
  }
  const file = path.join(outDir, "og", page.image);
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, png);
}

// Printable ASCII, for the host and the sample URL in the mono face
const ascii = String.fromCharCode(...Array.from({ length: 95 }, (_, i) => i + 32));

// A Google Fonts subset holding only the characters the card draws, as base64
async function font(family: string, characters: string): Promise<string> {
  const text = encodeURIComponent([...new Set(characters)].join(""));
  const css = await fetchOk(`https://fonts.googleapis.com/css2?family=${family}&text=${text}`);
  const url = /src:\s*url\(([^)]+)\)/.exec(await css.text())?.[1];
  if (!url) throw new Error(`[jiyu-og] No font file for ${family}`);
  return Buffer.from(await (await fetchOk(url)).arrayBuffer()).toString("base64");
}

async function fetchOk(url: string): Promise<Response> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`[jiyu-og] ${url}: ${response.status}`);
  return response;
}

function withMeta(page: Page, { siteUrl, siteName }: Options): string {
  const image = `${siteUrl}/og/${page.image}`;
  const alt = page.card.tagline
    ? `${siteName}: ${page.card.tagline}`
    : `${page.card.title} - ${siteName}`;
  const description = escape(text(page.description));
  const tags = (...lines: string[]) => lines.join("\n  ");
  const edits: [string, string][] = [
    [
      `<meta property="og:type" content="website">`,
      tags(
        `<meta property="og:type" content="${page.card.tagline ? "website" : "article"}">`,
        `<meta property="og:site_name" content="${escape(siteName)}">`,
        `<meta property="og:locale" content="ja_JP">`,
      ),
    ],
    [
      `<meta property="og:image" content="${defaultOgImage(siteUrl)}">`,
      tags(
        `<meta property="og:image" content="${image}">`,
        `<meta property="og:image:type" content="image/png">`,
        `<meta property="og:image:width" content="1200">`,
        `<meta property="og:image:height" content="630">`,
        `<meta property="og:image:alt" content="${escape(alt)}">`,
      ),
    ],
    [
      `<meta name="twitter:image" content="${defaultOgImage(siteUrl)}">`,
      tags(
        `<meta name="twitter:image" content="${image}">`,
        `<meta name="twitter:image:alt" content="${escape(alt)}">`,
      ),
    ],
  ];
  // ox-content writes descriptions only from frontmatter, which these pages do not have
  if (!page.html.includes(`<meta name="description"`)) {
    edits.push([
      "</title>",
      tags(
        "</title>",
        `<meta name="description" content="${description}">`,
        `<meta property="og:description" content="${description}">`,
        `<meta name="twitter:description" content="${description}">`,
      ),
    ]);
  }
  return edits.reduce((html, [tag, replacement]) => {
    if (!html.includes(tag)) throw new Error(`[jiyu-og] ox-content no longer writes ${tag}`);
    return html.replace(tag, () => replacement);
  }, page.html);
}
