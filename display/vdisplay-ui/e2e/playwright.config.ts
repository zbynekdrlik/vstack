// vdisplay's page (vstack#51) through a real browser against the real service: the binary built
// with the `ui` feature over Trunk's dist/, on a throwaway config file.
import { defineConfig } from "@playwright/test";
import * as os from "node:os";
import * as path from "node:path";

const port = Number(process.env.VDISPLAY_PORT ?? 18790);
const bin = process.env.VDISPLAY_BIN ?? path.resolve(__dirname, "../../../target/debug/vdisplay");
// one directory per port, emptied when the service starts: the run begins on the defaults
const dir = path.join(os.tmpdir(), `vdisplay-e2e-${port}`);

export default defineConfig({
  testDir: ".",
  testMatch: "*.spec.ts",
  globalSetup: "./global-setup.ts",
  // one service, one config: the tests change it, so they run one after another
  workers: 1,
  fullyParallel: false,
  forbidOnly: true,
  retries: 0,
  reporter: [["list"]],
  use: { baseURL: `http://127.0.0.1:${port}` },
  webServer: {
    command: `rm -rf ${dir} && mkdir -p ${dir} && ${bin} --listen 127.0.0.1:${port} --config ${path.join(dir, "vdisplay.json")} --usage ${path.join(dir, "ui-usage.json")} --state ${path.join(dir, "state.json")}`,
    url: `http://127.0.0.1:${port}/api/status`,
    reuseExistingServer: false,
    timeout: 30_000,
    stdout: "pipe",
    stderr: "pipe",
  },
});
