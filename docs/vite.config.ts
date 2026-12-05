import { defineConfig } from "vite-plus";
import { oxContent } from "@ox-content/vite-plugin";
import { paper } from "@ox-content/theme-paper";
import { defaultOgImage, ogImages } from "./og/plugin.ts";

const outDir = "dist/docs";
const siteName = "jiyu";
// The jiyu-docs project on Void Cloud, as void project list shows it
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
        // paper's serif stack has no Japanese face, so the body fell back to a Mincho.
        // Name the gothics the OS already has: a plain stack downloads nothing, so a
        // reload does not swap fonts. BIZ UDPGothic (Morisawa's Universal Design gothic)
        // ships with Windows; macOS falls to Hiragino Sans
        theme: [
          paper,
          {
            fonts: {
              sans: '"BIZ UDPGothic", "Hiragino Sans", "Hiragino Kaku Gothic ProN", "Yu Gothic", YuGothic, Meiryo, "Noto Sans JP", "Noto Sans CJK JP", sans-serif',
            },
            // The docs put one sentence on each line; show those breaks instead of
            // running the sentences together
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
