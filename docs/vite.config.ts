import { defineConfig } from "vite-plus";
import { oxContent } from "@ox-content/vite-plugin";
import { paper } from "@ox-content/theme-paper";
import { defaultOgImage, ogImages } from "./og/plugin.ts";

const outDir = "dist/docs";
const siteName = "jiyu";
const siteUrl = "https://jiyu-docs.void.app";

export default defineConfig({
  plugins: [
    oxContent({
      srcDir: ".",
      outDir,
      highlight: true,
      docs: {
        enabled: false,
      },
      i18n: {
        enabled: true,
        defaultLocale: "ja",
        locales: [{ code: "ja", name: "日本語" }],
        hideDefaultLocale: true,
        check: false,
      },
      ssg: {
        siteName,
        siteUrl,
        ogImage: defaultOgImage(siteUrl),
        theme: [
          paper,
          {
            fonts: {
              sans: '"BIZ UDPGothic", "Hiragino Sans", "Hiragino Kaku Gothic ProN", "Yu Gothic", YuGothic, Meiryo, "Noto Sans JP", "Noto Sans CJK JP", sans-serif',
            },
            css: ".content p,.content li:not(:has(>ul,>ol)){white-space:pre-line}",
          },
        ],
      },
    }),
    ogImages({ outDir, siteUrl, siteName }),
  ],
  run: {
    tasks: {
      deploy: {
        command: [
          "vp build",
          "void deploy --project jiyu-docs --dir dist/docs",
        ],
        cache: false,
      },
    },
  },
});
