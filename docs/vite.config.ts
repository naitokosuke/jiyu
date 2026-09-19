import { defineConfig } from "vite-plus";
import { oxContent } from "@ox-content/vite-plugin";
import { paper } from "@ox-content/theme-paper";

export default defineConfig({
  plugins: [
    oxContent({
      srcDir: ".",
      outDir: "dist/docs",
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
        siteName: "jiyu",
        theme: paper,
      },
    }),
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
