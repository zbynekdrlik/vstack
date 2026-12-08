// The box's own settings page (vstack#51, owner 7.12.2026: the fallback when dcontroller has a
// problem): it shows the version and health, saves a change the service applies, shows a refused
// value, and never overwrites a change another editor (dcontroller) made meanwhile.
import { test, expect, Page, ConsoleMessage } from "@playwright/test";

let consoleLines: string[] = [];

function watchConsole(page: Page) {
  consoleLines = [];
  page.on("console", (m: ConsoleMessage) => {
    if (m.type() === "error" || m.type() === "warning") consoleLines.push(`${m.type()}: ${m.text()}`);
  });
  page.on("pageerror", (e) => consoleLines.push(`pageerror: ${e.message}`));
}

async function open(page: Page) {
  watchConsole(page);
  await page.goto("/");
  // the form is filled from the saved config, the header from the live status
  await expect(page.locator("input[name=gain_db]")).not.toHaveValue("");
  await expect(page.locator("#version")).toHaveText(/^v\d+\.\d+\.\d+$/);
}

async function config(request: import("@playwright/test").APIRequestContext) {
  return (await request.get("/api/config")).json();
}

test.beforeEach(async ({ request }) => {
  // every test starts from the defaults global-setup read (no If-Match: taken as is)
  const r = await request.put("/api/config", { data: JSON.parse(process.env.VDISPLAY_DEFAULTS!) });
  expect(r.ok()).toBeTruthy();
});

test("shows the version, health and problems of the running service", async ({ page, request }) => {
  // pinned to a source no network has: the service judges itself bad and names it
  const cfg = await config(request);
  cfg.video.ndi_source = "NO-SUCH-BOX (e2e)";
  expect((await request.put("/api/config", { data: cfg })).ok()).toBeTruthy();
  await open(page);
  const status = await (await request.get("/api/status")).json();
  await expect(page.locator("#version")).toHaveText(`v${status.version}`);
  await expect(page.locator("#health")).toHaveText("bad");
  await expect(page.locator("#health")).toHaveClass("bad");
  await expect(page.locator("#problems li").first()).toContainText("NO-SUCH-BOX (e2e)");
  expect(consoleLines).toEqual([]);
});

test("a saved change is applied by the service", async ({ page, request }) => {
  await open(page);
  await page.locator("input[name=gain_db]").fill("6.5");
  await page.locator("input[name=ndi_source]").fill("STUDIO (program)");
  await page.locator("select[name=audio_source]").selectOption("off");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  const cfg = await config(request);
  expect(cfg.audio.gain_db).toBe(6.5);
  expect(cfg.audio.source).toBe("off");
  expect(cfg.video.ndi_source).toBe("STUDIO (program)");
  // a second save from the same page carries the new revision and goes through
  await page.locator("input[name=gain_db]").fill("3");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).audio.gain_db).toBe(3);
  // after a reload the page shows what was saved
  await page.reload();
  await expect(page.locator("input[name=gain_db]")).toHaveValue("3");
  await expect(page.locator("input[name=ndi_source]")).toHaveValue("STUDIO (program)");
  expect(consoleLines).toEqual([]);
});

test("a value out of bounds is named by the page and never sent", async ({ page, request }) => {
  await open(page);
  const before = await config(request);
  // the page checks with the service's own rules (vdisplay_config::validate) before it sends
  const puts: string[] = [];
  page.on("request", (r) => {
    if (r.method() === "PUT") puts.push(r.url());
  });
  await page.locator("input[name=gain_db]").fill("41");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText(/^audio\.gain_db 41/);
  await expect(page.locator("#message")).toHaveClass(/bad/);
  expect(puts).toEqual([]);
  expect(await config(request)).toEqual(before);
  expect(consoleLines).toEqual([]);
});

test("a change made elsewhere meanwhile is not overwritten", async ({ page, request }) => {
  await open(page);
  // dcontroller changes the config after the page read it
  const theirs = await config(request);
  theirs.audio.gain_db = -12;
  expect((await request.put("/api/config", { data: theirs })).ok()).toBeTruthy();
  // the page's save is made from the old revision: refused, and the form reloads theirs
  await page.locator("input[name=gain_db]").fill("9");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toContainText("changed elsewhere");
  await expect(page.locator("input[name=gain_db]")).toHaveValue("-12");
  expect((await config(request)).audio.gain_db).toBe(-12);
  // made again on the reloaded form, the change goes through
  await page.locator("input[name=gain_db]").fill("9");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).audio.gain_db).toBe(9);
  // the browser logs the refused request's 412 itself; that line is this test's expected outcome
  expect(consoleLines.filter((l) => !l.includes("412"))).toEqual([]);
});

test("the box's listed values are offered for the fields", async ({ page, request }) => {
  await open(page);
  // the page has its listing (what the box saw) once the form says so
  await expect(page.locator("form")).toHaveAttribute("data-sources", "read");
  const sources = await (await request.get("/api/sources")).json();
  const values = (id: string) =>
    page.locator(`#${id} option`).evaluateAll((o) => o.map((e) => (e as HTMLOptionElement).value));
  // the card picker offers auto, then each card the box lists
  await expect.poll(() => values("card-options")).toEqual([
    "auto",
    ...sources.cards.map((c: { path: string }) => c.path),
  ]);
  await expect.poll(() => values("pcm-options")).toEqual(sources.pcms);
  // the NDI sources the box sees (none on a CI runner; dev1 sees the rig's)
  const ndi = await values("ndi_source-options");
  expect(new Set(ndi)).toEqual(new Set(sources.ndi.map((s: { name: string }) => s.name)));
  expect(consoleLines).toEqual([]);
});

test("a lost status connection clears the health and connects again", async ({ page, request }) => {
  const cfg = await config(request);
  cfg.video.ndi_source = "NO-SUCH-BOX (e2e)";
  expect((await request.put("/api/config", { data: cfg })).ok()).toBeTruthy();
  // the status socket passes through the test, which can close it as a service restart would
  const sockets: import("@playwright/test").WebSocketRoute[] = [];
  await page.routeWebSocket("**/api/ws", (ws) => {
    ws.connectToServer();
    sockets.push(ws);
  });
  await open(page);
  await expect(page.locator("#health")).toHaveText("bad");
  await sockets[0].close();
  // never a stale verdict: the health shows nothing until the status comes again
  await expect(page.locator("#health")).toHaveText("-");
  await expect(page.locator("#problems li")).toHaveCount(0);
  await expect(page.locator("#health")).toHaveText("bad");
  expect(sockets.length).toBe(2);
  expect(consoleLines).toEqual([]);
});

test("the sound and picture choice is saved, lowest latency by default", async ({ page, request }) => {
  // owner 8.12.2026 (vstack#51): the sound is never padded unless lip_sync is chosen
  await open(page);
  await expect(page.locator("select[name=sync]")).toHaveValue("lowest_latency");
  await page.locator("select[name=sync]").selectOption("lip_sync");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).audio.sync).toBe("lip_sync");
  await page.reload();
  await expect(page.locator("select[name=sync]")).toHaveValue("lip_sync");
  // the status figures the choice is measured by are on the page (none measured without a box)
  await expect(page.getByText("Sound delay ms")).toBeVisible();
  await expect(page.getByText("Picture waits ms")).toBeVisible();
  expect(consoleLines).toEqual([]);
});

test("the output's cost is on the page: page faults per second and the draw time", async ({ page }) => {
  // vstack#51: the A/B beside camera-box's capture reads these (no HDMI output here: no draw)
  await open(page);
  const figure = (label: string) =>
    page.locator(".figure", { has: page.getByText(label, { exact: true }) }).locator("b");
  // the process faults while it runs: once a rate period has passed the rate is above 0
  await expect(figure("Page faults / s")).toHaveText(/^(0\.\d*[1-9]\d*|[1-9]\d*(\.\d+)?)$/);
  await expect(figure("Draw µs (median)")).toHaveText("-");
  await expect(figure("Draw µs (p99)")).toHaveText("-");
  expect(consoleLines).toEqual([]);
});

test("the NDI stream choice is saved and applied, the full picture by default", async ({ page, request }) => {
  // vstack#51: preview = NDI's low-bandwidth proxy stream (a lighter decode)
  await open(page);
  await expect(page.locator("select[name=bandwidth]")).toHaveValue("full");
  await page.locator("select[name=bandwidth]").selectOption("preview");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  const cfg = await config(request);
  expect(cfg.video.bandwidth).toBe("preview");
  // the status echoes the applied config (no NDI source here: no receiver to report its stream)
  const status = await (await request.get("/api/status")).json();
  expect(status.config.video.bandwidth).toBe("preview");
  await page.reload();
  await expect(page.locator("select[name=bandwidth]")).toHaveValue("preview");
  // and back
  await page.locator("select[name=bandwidth]").selectOption("full");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).video.bandwidth).toBe("full");
  expect(consoleLines).toEqual([]);
});

test("the service's own CPU use is on the page beside the page faults", async ({ page, request }) => {
  // vstack#51: the A/B beside camera-box's capture reads it (process utime + stime per period)
  await open(page);
  const figure = (label: string) =>
    page.locator(".figure", { has: page.getByText(label, { exact: true }) }).locator("b");
  await expect(figure("CPU %")).toHaveText(/^\d+\.\d$/);
  const first = (await (await request.get("/api/status")).json()).totals.cpu_us;
  expect(first).toBeGreaterThan(0);
  // the process keeps spending CPU (its status loop, the page's socket): the total grows
  await expect
    .poll(async () => (await (await request.get("/api/status")).json()).totals.cpu_us)
    .toBeGreaterThan(first);
  expect(consoleLines).toEqual([]);
});

test("the formats line is empty while nothing is connected or open", async ({ page, request }) => {
  // vstack#51: "NDI <colour>, <stream> stream · output <format>" shows only what is known; pinned
  // to a source no network has and with no DRM card this account can open, neither is
  const cfg = await config(request);
  cfg.video.ndi_source = "NO-SUCH-BOX (e2e)";
  expect((await request.put("/api/config", { data: cfg })).ok()).toBeTruthy();
  await open(page);
  await expect(page.locator("#health")).toHaveText("bad");
  const status = await (await request.get("/api/status")).json();
  expect([status.ndi_color, status.ndi_bandwidth, status.output_format]).toEqual([null, null, null]);
  await expect(page.locator("#formats")).toHaveText("");
  expect(consoleLines).toEqual([]);
});
