import { defineConfig } from "astro/config";

export default defineConfig({
  site: "https://sonafolio.acourtiol.com",
  output: "static",
  trailingSlash: "always",
  build: {
    assets: "_assets",
  },
});
