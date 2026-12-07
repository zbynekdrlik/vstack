// The service's defaults, read once before any test changes the config (a fresh config file):
// every test starts from them, also in a worker Playwright restarts after a failure.
import type { FullConfig } from "@playwright/test";

export default async function globalSetup(config: FullConfig) {
  const base = config.projects[0].use.baseURL;
  const r = await fetch(`${base}/api/config`);
  if (!r.ok) throw new Error(`reading the defaults: HTTP ${r.status}`);
  process.env.VDISPLAY_DEFAULTS = await r.text();
}
