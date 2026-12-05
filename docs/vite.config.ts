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
        // paper's serif stack has no Japanese face, so the body fell back to a Mincho;
        // BIZ UDPGothic is Morisawa's Universal Design gothic, drawn for reading
        theme: [
          paper,
          {
            fonts: {
              sans: {
                family: "BIZ UDPGothic",
                path: "@fontsource/biz-udpgothic",
                weights: [400, 700],
                subsets: ["japanese"],
                selfHost: true,
                fallbacks: ['"Hiragino Sans"', '"Yu Gothic"', "sans-serif"],
              },
            },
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
