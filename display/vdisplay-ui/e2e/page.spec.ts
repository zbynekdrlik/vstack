// The box's own settings page (vstack#51, owner 7.12.2026: the fallback when dcontroller has a
// problem): it shows the version and health, saves a change the service applies, shows a refused
// value, and never overwrites a change another editor (dcontroller) made meanwhile. vstack#67:
// a screen per HDMI output, each with its own section; the form edits one screen at a time.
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
  cfg.screens.auto.video.ndi_source = "NO-SUCH-BOX (e2e)";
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
  expect(cfg.screens.auto.audio.gain_db).toBe(6.5);
  expect(cfg.screens.auto.audio.source).toBe("off");
  expect(cfg.screens.auto.video.ndi_source).toBe("STUDIO (program)");
  // a second save from the same page carries the new revision and goes through
  await page.locator("input[name=gain_db]").fill("3");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).screens.auto.audio.gain_db).toBe(3);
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
  await expect(page.locator("#message")).toHaveText(/^screens\.auto\.audio\.gain_db 41/);
  await expect(page.locator("#message")).toHaveClass(/bad/);
  expect(puts).toEqual([]);
  expect(await config(request)).toEqual(before);
  expect(consoleLines).toEqual([]);
});

test("a change made elsewhere meanwhile is not overwritten", async ({ page, request }) => {
  await open(page);
  // dcontroller changes the config after the page read it
  const theirs = await config(request);
  theirs.screens.auto.audio.gain_db = -12;
  expect((await request.put("/api/config", { data: theirs })).ok()).toBeTruthy();
  // the page's save is made from the old revision: refused, and the form reloads theirs
  await page.locator("input[name=gain_db]").fill("9");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toContainText("changed elsewhere");
  await expect(page.locator("input[name=gain_db]")).toHaveValue("-12");
  expect((await config(request)).screens.auto.audio.gain_db).toBe(-12);
  // made again on the reloaded form, the change goes through
  await page.locator("input[name=gain_db]").fill("9");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).screens.auto.audio.gain_db).toBe(9);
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
  cfg.screens.auto.video.ndi_source = "NO-SUCH-BOX (e2e)";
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
  expect((await config(request)).screens.auto.audio.sync).toBe("lip_sync");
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
  expect(cfg.screens.auto.video.bandwidth).toBe("preview");
  // the status echoes the applied config (no NDI source here: no receiver to report its stream)
  const status = await (await request.get("/api/status")).json();
  expect(status.config.screens.auto.video.bandwidth).toBe("preview");
  await page.reload();
  await expect(page.locator("select[name=bandwidth]")).toHaveValue("preview");
  // and back
  await page.locator("select[name=bandwidth]").selectOption("full");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).screens.auto.video.bandwidth).toBe("full");
  expect(consoleLines).toEqual([]);
});

test("the library that receives is saved and applied, ours by default", async ({ page, request }) => {
  await open(page);
  await expect(page.locator("select[name=library]")).toHaveValue("nstack");
  await expect(page.locator("#receivers")).toContainText("(full stream, nstack) → auto");
  // its file is not here: the page says what receives in its place, and why
  const inItsPlace = /auto: nstack cannot be used: nstack was not found.*; (the NDI SDK is used|nor can the NDI SDK: )/;
  await expect(page.locator("#problems li", { hasText: inItsPlace })).toBeVisible();
  await page.locator("select[name=library]").selectOption("sdk");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  const status = await (await request.get("/api/status")).json();
  expect(status.config.screens.auto.video.library).toBe("sdk");
  await expect(page.locator("#receivers")).toContainText("(full stream) → auto");
  await expect(page.locator("#problems li", { hasText: "nstack" })).toHaveCount(0);
  await page.reload();
  await expect(page.locator("select[name=library]")).toHaveValue("sdk");
  // and back
  await page.locator("select[name=library]").selectOption("nstack");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).screens.auto.video.library).toBe("nstack");
  await expect(page.locator("#receivers")).toContainText("(full stream, nstack) → auto");
  await expect(page.locator("#problems li", { hasText: inItsPlace })).toBeVisible();
  expect(consoleLines).toEqual([]);
});

test("the service's own CPU use is on the page beside the page faults", async ({ page, request }) => {
  // vstack#51: the A/B beside camera-box's capture reads it (process utime + stime per period)
  await open(page);
  const figure = (label: string) =>
    page.locator(".figure", { has: page.getByText(label, { exact: true }) }).locator("b");
  await expect(figure("CPU %")).toHaveText(/^\d+\.\d$/);
  const first = (await (await request.get("/api/status")).json()).screens.auto.totals.cpu_us;
  expect(first).toBeGreaterThan(0);
  // the process keeps spending CPU (its status loop, the page's socket): the total grows
  await expect
    .poll(async () => (await (await request.get("/api/status")).json()).screens.auto.totals.cpu_us)
    .toBeGreaterThan(first);
  expect(consoleLines).toEqual([]);
});

test("the formats line is empty while nothing is connected or open", async ({ page, request }) => {
  // vstack#51: "NDI <colour>, <stream> stream · output <format>" shows only what is known; pinned
  // to a source no network has and with no DRM card this account can open, neither is
  const cfg = await config(request);
  cfg.screens.auto.video.ndi_source = "NO-SUCH-BOX (e2e)";
  expect((await request.put("/api/config", { data: cfg })).ok()).toBeTruthy();
  await open(page);
  await expect(page.locator("#health")).toHaveText("bad");
  const status = await (await request.get("/api/status")).json();
  const auto = status.screens.auto;
  expect([auto.ndi_color, auto.ndi_bandwidth, auto.ndi_frame, auto.output_format]).toEqual([
    null,
    null,
    null,
    null,
  ]);
  await expect(page.locator("#screen-auto .formats")).toHaveText("");
  expect(consoleLines).toEqual([]);
});

async function putScreens(request: import("@playwright/test").APIRequestContext, screens: object) {
  const r = await request.put("/api/config", { data: { version: 2, screens } });
  expect(r.ok()).toBeTruthy();
}

test("each screen has its own section and screens on one source share one receiver", async ({ page, request }) => {
  // vstack#67 (owner 9.12.2026): every HDMI output its own NDI stream; the same stream on two
  // ports is received once and shown on both
  const pinned = { video: { ndi_source: "NO-SUCH-BOX (e2e)" } };
  await putScreens(request, {
    "HDMI-A-1": pinned,
    "HDMI-A-2": pinned,
    "HDMI-A-3": { video: { ndi_source: "OTHER-BOX (e2e)" } },
  });
  await open(page);
  await expect(page.locator("section.screen")).toHaveCount(3);
  for (const k of ["HDMI-A-1", "HDMI-A-2", "HDMI-A-3"]) {
    await expect(page.locator(`#screen-${k} h2`)).toContainText(k);
    await expect(page.locator(`#screen-${k} .health`)).toHaveText("bad");
  }
  // the process health is the worst screen's, each problem names its screen
  await expect(page.locator("#health")).toHaveText("bad");
  await expect(page.locator("#problems li").first()).toContainText("HDMI-A-1: ");
  const status = await (await request.get("/api/status")).json();
  expect(status.receivers.map((r: { source: string; screens: string[] }) => [r.source, r.screens])).toEqual([
    ["NO-SUCH-BOX (e2e)", ["HDMI-A-1", "HDMI-A-2"]],
    ["OTHER-BOX (e2e)", ["HDMI-A-3"]],
  ]);
  await expect(page.locator("#receivers")).toContainText("NO-SUCH-BOX (e2e) (full stream, nstack) → HDMI-A-1, HDMI-A-2");
  // the form edits the screen picked; the others are untouched
  await expect(page.locator("select[name=editing]")).toHaveValue("HDMI-A-1");
  await page.locator("select[name=editing]").selectOption("HDMI-A-3");
  await expect(page.locator("input[name=ndi_source]")).toHaveValue("OTHER-BOX (e2e)");
  await page.locator("input[name=gain_db]").fill("4");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  const cfg = await config(request);
  expect(cfg.screens["HDMI-A-3"].audio.gain_db).toBe(4);
  expect(cfg.screens["HDMI-A-1"].audio.gain_db).toBe(0);
  await expect(page.locator("select[name=editing]")).toHaveValue("HDMI-A-3");
  expect(consoleLines).toEqual([]);
});

test("a screen is switched off, moved to another connector and removed", async ({ page, request }) => {
  await putScreens(request, { "HDMI-A-1": {}, "HDMI-A-2": {} });
  await open(page);
  await page.locator("select[name=editing]").selectOption("HDMI-A-2");
  await expect(page.locator("input[name=enabled]")).toBeChecked();
  await page.locator("input[name=enabled]").uncheck();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).screens["HDMI-A-2"].enabled).toBe(false);
  // a dark port is no problem and takes no receiver
  await expect(page.locator("#screen-HDMI-A-2 .ndi")).toHaveText("dark (disabled)");
  await expect(page.locator("#screen-HDMI-A-2 .health")).toHaveText("ok");
  const status = await (await request.get("/api/status")).json();
  expect(status.receivers.map((r: { screens: string[] }) => r.screens)).toEqual([["HDMI-A-1"]]);
  // a new connector moves the screen; one another screen has is refused by name
  await page.locator("input[name=screen]").fill("HDMI-A-1");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("screens.HDMI-A-1: a second screen on the same connector");
  await page.locator("input[name=screen]").fill("HDMI-A-3");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect(Object.keys((await config(request)).screens)).toEqual(["HDMI-A-1", "HDMI-A-3"]);
  await expect(page.locator("select[name=editing]")).toHaveValue("HDMI-A-3");
  await page.getByRole("button", { name: "Remove screen" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect(Object.keys((await config(request)).screens)).toEqual(["HDMI-A-1"]);
  await expect(page.locator("section.screen")).toHaveCount(1);
  await expect(page.locator("select[name=editing]")).toHaveValue("HDMI-A-1");
  expect(consoleLines).toEqual([]);
});

test("a new screen takes the first connector the box lists without one", async ({ page, request }) => {
  await open(page);
  await expect(page.locator("form")).toHaveAttribute("data-sources", "read");
  const sources = await (await request.get("/api/sources")).json();
  const listed: string[] = sources.cards.flatMap((c: { connectors: { name: string }[] }) =>
    c.connectors.map((k) => k.name),
  );
  await page.getByRole("button", { name: "Add screen" }).click();
  if (listed.length === 0) {
    // a CI runner lists no card: nothing to add, said so
    await expect(page.locator("#message")).toHaveText("every connector the box lists has its screen");
    await expect(page.locator("#message")).toHaveClass(/bad/);
  } else {
    await expect(page.locator("select[name=editing]")).toHaveValue(listed[0]);
    await expect(page.locator("input[name=screen]")).toHaveValue(listed[0]);
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.locator("#message")).toHaveText("Saved and applied.");
    expect(Object.keys((await config(request)).screens)).toContain(listed[0]);
  }
  expect(consoleLines).toEqual([]);
});

/** A core list as the page writes it: runs as a-b, the rest by commas (vdisplay_config::cpus). */
function coreText(cores: number[]): string {
  const parts: string[] = [];
  for (let i = 0; i < cores.length; ) {
    let end = i;
    while (end + 1 < cores.length && cores[end + 1] === cores[end] + 1) end++;
    parts.push(end === i ? `${cores[i]}` : `${cores[i]}-${cores[end]}`);
    i = end + 1;
  }
  return parts.join(",");
}

test("the box's CPU cores are saved, applied and shown, and a bad list is refused by name", async ({ page, request }) => {
  // vstack#51: the service runs on the cores it was started with until the config names some
  const start: number[] = (await (await request.get("/api/status")).json()).cpus;
  expect(start.length).toBeGreaterThan(0);
  await open(page);
  await expect(page.locator("input[name=cpus]")).toHaveValue("");
  // one core the service may use (a CI runner or dev1 has its own set)
  const one = start[start.length - 1];
  await page.locator("input[name=cpus]").fill(`${one}`);
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).cpus).toEqual([one]);
  // the live status shows the set the process runs on now
  await expect(page.locator("#cpus")).toHaveText(`${one}`);
  expect((await (await request.get("/api/status")).json()).cpus_error).toBeNull();
  // a list the page cannot read is named and never sent
  const puts: string[] = [];
  page.on("request", (r) => {
    if (r.method() === "PUT") puts.push(r.url());
  });
  await page.locator("input[name=cpus]").fill("3-1");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText(/^cpus "3-1": the range 3-1 runs high to low/);
  await expect(page.locator("#message")).toHaveClass(/bad/);
  await page.locator("input[name=cpus]").fill("0,0");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("cpus: core 0 listed twice");
  expect(puts).toEqual([]);
  expect((await config(request)).cpus).toEqual([one]);
  // blank goes back to every core it was started with
  await page.locator("input[name=cpus]").fill("");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator("#message")).toHaveText("Saved and applied.");
  expect((await config(request)).cpus).toBeNull();
  await expect(page.locator("#cpus")).toHaveText(coreText(start));
  expect(consoleLines).toEqual([]);
});

// vstack#66 (fleet rule airuleset#1450): every control is recorded by the page's usage log.
// The same selector as vdisplay_config::usage::CONTROL_SELECTOR.
const CONTROLS = "button, input, select, textarea, a[href], form, summary, [role=button], [data-testid]";

async function used(request: import("@playwright/test").APIRequestContext, control: string, kind: string) {
  const sum = await (await request.get("/api/ui-usage/summary")).json();
  const row = sum.controls.find((r: any) => r.page === "/" && r.control === control && r.kind === kind);
  return row ? row.count : 0;
}

// the page hides (a tab switched away): what it buffered goes by beacon at once
async function hide(page: Page) {
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
    document.dispatchEvent(new Event("visibilitychange"));
  });
}

test("every control on the page has a name the usage log records", async ({ page }) => {
  await open(page);
  // the screen form shows every control the page has
  const unnamed = await page.locator(CONTROLS).evaluateAll((els) =>
    els
      .filter((e) => !(e.getAttribute("data-testid") || "").trim() && !(e.getAttribute("name") || "").trim())
      .map((e) => e.outerHTML.slice(0, 80)),
  );
  expect(unnamed).toEqual([]);
  expect(await page.locator(CONTROLS).count()).toBeGreaterThan(15);
  // a second screen in the form and its section on the page: still every control named
  await page.locator("button[name=add]").click();
  const after = await page.locator(CONTROLS).evaluateAll((els) =>
    els.filter((e) => !(e.getAttribute("data-testid") || "").trim() && !(e.getAttribute("name") || "").trim()).length,
  );
  expect(after).toBe(0);
  expect(consoleLines).toEqual([]);
});

test("using a control shows up in the usage summary, an automated session records nothing", async ({ page, browser, request }) => {
  const add0 = await used(request, "add", "click");
  const bw0 = await used(request, "bandwidth", "change");
  // a Playwright page is an automated session (navigator.webdriver): nothing is recorded
  await open(page);
  await page.locator("button[name=add]").click();
  await hide(page);
  await page.waitForTimeout(1000);
  expect(await used(request, "add", "click")).toBe(add0);
  expect(consoleLines).toEqual([]);
  // the same page as an operator's browser
  const ctx = await browser.newContext();
  const human = await ctx.newPage();
  await human.addInitScript(() => Object.defineProperty(Navigator.prototype, "webdriver", { get: () => false }));
  await open(human);
  await human.locator("button[name=add]").click();
  await human.locator("select[name=bandwidth]").selectOption("preview");
  await hide(human);
  await expect.poll(() => used(request, "add", "click")).toBe(add0 + 1);
  expect(await used(request, "bandwidth", "change")).toBe(bw0 + 1);
  const sum = await (await request.get("/api/ui-usage/summary?days=1")).json();
  const add = sum.controls.find((r: any) => r.control === "add" && r.kind === "click");
  expect(add.days_used).toBe(1);
  expect(add.last_ms).toBeGreaterThanOrEqual(add.first_ms);
  expect(consoleLines).toEqual([]);
  await ctx.close();
});
