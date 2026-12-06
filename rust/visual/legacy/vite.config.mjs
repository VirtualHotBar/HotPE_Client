import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";

export default defineConfig({
  root: "./view",
  resolve: {
    alias: {
      electron: fileURLToPath(new URL("./view/stubs/electron.js", import.meta.url)),
    },
  },
  plugins: [
    {
      name: "legacy-react-virtualized",
      transform(code, id) {
        if (id.endsWith("react-virtualized/dist/es/WindowScroller/utils/onScroll.js")) {
          return code.replace(/^.*bpfrpt_proptype_WindowScroller.*$/gm, "");
        }
      },
    },
  ],
  build: {
    outDir: "../dist",
    // The fixture directory is created and owned by prepare.py.
    emptyOutDir: true,
  },
});
