#!/usr/bin/env node
// Playwright helper for the browser adapter line protocol: one JSON command in,
// one JSON answer with "ok" out. The host reviews the command line:
//   node browser-helper.mjs <playwright module> <headless shell> [--downloads=<folder>] [origin...|*]
// It is always headless and keeps the Chromium sandbox. Its one launch flag only
// removes network access.
import { constants } from "node:fs";
import { chmod, copyFile, realpath, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const MAX_TEXT = 64 * 1024;
const TIMEOUT = 8000;
// Bounds of one browser.
const MAX_DOWNLOADS = 100;
const MAX_DOWNLOAD_BYTES = 1024 * 1024 * 1024;

export function allowed(raw, origins) {
  let url;
  try {
    url = new URL(raw);
  } catch {
    return false;
  }
  if (
    !["http:", "https:"].includes(url.protocol) ||
    url.username ||
    url.password
  )
    return false;
  const host = url.hostname.replace(/^\[|\]$/g, "").replace(/\.$/, "");
  if (
    host.startsWith("169.254.") ||
    host.startsWith("fe80:") ||
    host === "metadata.google.internal" ||
    // The AWS metadata and pod credential services.
    host.startsWith("fd00:ec2:")
  )
    return false;
  if (host.startsWith("::ffff:a9fe:")) return false;
  return origins.includes("*") || origins.includes(url.origin);
}

// The browser does not route redirect hops. A document redirect becomes a new
// navigation, which is checked again. Other redirects are refused.
export async function guard(route, origins) {
  const request = route.request();
  if (!allowed(request.url(), origins)) return route.abort();
  try {
    const response = await route.fetch({ maxRedirects: 0 });
    const status = response.status();
    if (status < 300 || status >= 400 || status === 304)
      return await route.fulfill({ response });
    const location = response.headers().location;
    // A 307 or 308 repeats the body, which a new navigation cannot do.
    if (
      !location ||
      !request.isNavigationRequest() ||
      (status > 303 && request.method() !== "GET")
    )
      return await route.abort();
    const next = new URL(location, request.url()).href;
    if (!allowed(next, origins)) return await route.abort();
    const escaped = next
      .replaceAll("&", "&amp;")
      .replaceAll('"', "&quot;")
      .replaceAll("<", "&lt;");
    return await route.fulfill({
      status: 200,
      contentType: "text/html",
      body: `<meta name="spore-redirect" http-equiv="refresh" content="0;url=${escaped}">`,
    });
  } catch {
    return route.abort();
  }
}

// Requests that start a download skip the route handler, so the browser itself
// must refuse these addresses. With no allowed origin it resolves nothing.
export function blockedHosts(origins) {
  const hosts = origins.length
    ? [
        "169.254.*",
        "fe80:*",
        "metadata.google.internal*",
        "fd00:ec2:*",
        "::ffff:a9fe:*",
      ]
    : ["*"];
  return (
    "--host-resolver-rules=" +
    hosts.map((host) => `MAP ${host} ~NOTFOUND`).join(",")
  );
}

// A page chooses the name, so it keeps no directory, control character, or
// leading dot. A name that Spore treats as a secret file would stop the
// browser, so it changes too.
export function fileName(suggested) {
  let base = path
    .basename(String(suggested))
    .replace(/[\u0000-\u001f\u007f\\]/g, "_")
    .replace(/^\.+/, "");
  const extension = path.extname(base).slice(0, 16);
  base =
    base.slice(0, base.length - extension.length).slice(0, 100) + extension ||
    "download";
  if (/^id_(rsa|ed25519)/i.test(base)) base = `download-${base}`;
  return /\.pem$/i.test(base) ? `${base}.download` : base;
}

// Saves downloads as new files in folder, and records each result for the next
// answer. Without a folder it only records the refusal.
export function keeper(folder, origins) {
  const pending = [];
  const results = [];
  let files = 0;
  let active = 0;
  let bytes = 0;
  async function save(download) {
    if (!folder)
      throw new Error(
        "blocked: the user can enable Browser downloads in /settings",
      );
    const url = download.url();
    if (
      !url.startsWith("blob:") &&
      !url.startsWith("data:") &&
      !allowed(url, origins)
    )
      throw new Error("the source is not allowed");
    if (files >= MAX_DOWNLOADS)
      throw new Error("too many downloads for one browser");
    files++;
    const source = await download.path();
    const { size } = await stat(source);
    if (bytes + size > MAX_DOWNLOAD_BYTES)
      throw new Error("the downloads of this browser are too large");
    bytes += size;
    const { name, ext } = path.parse(fileName(download.suggestedFilename()));
    for (let copy = 0; ; copy++) {
      const target = path.join(
        folder,
        copy ? `${name}-${copy}${ext}` : name + ext,
      );
      try {
        await copyFile(source, target, constants.COPYFILE_EXCL);
      } catch (error) {
        if (error.code === "EEXIST" && copy < 1000) continue;
        throw error;
      }
      await chmod(target, 0o600);
      await download.delete();
      return { path: target, bytes: size };
    }
  }
  return {
    watch(page) {
      page.on("download", (download) => {
        active++;
        pending.push(
          save(download)
            .then(
              (saved) => results.push(saved),
              (error) => {
                download.delete?.().catch(() => {});
                results.push({
                  url: download.url().slice(0, 200),
                  error: String(error.message).slice(0, 200),
                });
              },
            )
            .finally(() => active--),
        );
      });
    },
    // Waits for the running saves, but not longer than the limit.
    async settle(limit) {
      let timer;
      await Promise.race([
        Promise.all(pending),
        new Promise((done) => {
          timer = setTimeout(done, limit);
        }),
      ]);
      clearTimeout(timer);
    },
    take: () => results.splice(0, 50),
    running: () => active,
  };
}

function bounded(text) {
  const bytes = Buffer.from(String(text));
  if (bytes.length <= MAX_TEXT) return { text: String(text), truncated: false };
  let cut = bytes.subarray(0, MAX_TEXT).toString();
  while (cut.endsWith("\uFFFD")) cut = cut.slice(0, -1);
  return { text: cut, truncated: true };
}

// A new file inside the working directory only. An existing file or link fails.
async function save(target, data) {
  const root = await realpath(process.cwd());
  const full = path.resolve(root, target);
  const parent = await realpath(path.dirname(full));
  if (parent !== root && !parent.startsWith(root + path.sep))
    throw new Error("path is outside the workspace");
  await writeFile(path.join(parent, path.basename(full)), data, {
    flag: "wx",
    mode: 0o600,
  });
}

async function single(page, selector) {
  const locator = page.locator(selector);
  const matches = await locator.count();
  if (matches !== 1) throw new Error(`selector matched ${matches} elements`);
  return locator;
}

export async function run(page, origins, request) {
  switch (request.command) {
    case "navigate":
      if (!allowed(request.url, origins))
        throw new Error("URL is not an allowed origin");
      try {
        await page.goto(request.url, { timeout: TIMEOUT });
      } catch (error) {
        // The address is a file. The download list reports it.
        if (/Download is starting/.test(error.message))
          return { url: page.url() };
        // The error page loads late and would break the next command.
        await page.waitForTimeout(500);
        throw error;
      }
      await page
        .locator('meta[name="spore-redirect"]')
        .waitFor({ state: "detached", timeout: TIMEOUT });
      await page.waitForLoadState("load", { timeout: TIMEOUT });
      if (page.url() !== "about:blank" && !allowed(page.url(), origins))
        throw new Error("the page was refused");
      return { url: page.url() };
    case "read": {
      const locator = request.selector
        ? await single(page, request.selector)
        : page.locator("body");
      return {
        url: page.url(),
        ...bounded(await locator.innerText({ timeout: TIMEOUT })),
      };
    }
    case "click":
      await (await single(page, request.selector)).click({ timeout: TIMEOUT });
      return {};
    case "type":
      await (
        await single(page, request.selector)
      ).fill(request.text, {
        timeout: TIMEOUT,
      });
      return {};
    case "evaluate": {
      // An undefined result is left out, which differs from null.
      const value = await page.evaluate(request.text);
      const encoded = JSON.stringify(value);
      if (Buffer.byteLength(encoded ?? "") > MAX_TEXT)
        throw new Error("result is too large");
      return { value };
    }
    case "wait":
      await page.waitForTimeout(request.milliseconds);
      return {};
    case "screenshot":
      await save(request.path, await page.screenshot({ timeout: TIMEOUT }));
      return { path: request.path };
    default:
      throw new Error("unsupported command");
  }
}

async function main(module, executablePath, options) {
  const folder = options
    .find((option) => option.startsWith("--downloads="))
    ?.slice("--downloads=".length);
  const origins = options.filter((option) => !option.startsWith("--"));
  const downloads = keeper(folder, origins);
  let browser, page;
  try {
    if (!module || !path.isAbsolute(module))
      throw new Error("give the absolute path of the Playwright module");
    const { chromium } = await import(pathToFileURL(module).href);
    if (!executablePath || !path.isAbsolute(executablePath))
      throw new Error("give the absolute path of the browser");
    browser = await chromium.launch({
      executablePath,
      headless: true,
      chromiumSandbox: true,
      args: [blockedHosts(origins)],
    });
    const context = await browser.newContext({
      serviceWorkers: "block",
      acceptDownloads: Boolean(folder),
    });
    context.on("page", (opened) => downloads.watch(opened));
    await context.route("**/*", (route) => guard(route, origins));
    await context.routeWebSocket("**/*", (socket) => socket.close());
    page = await context.newPage();
  } catch (error) {
    // A missing engine or sandbox fails here. Nothing is downloaded or relaxed.
    process.stderr.write(`browser helper cannot start: ${error.message}\n`);
    await browser?.close();
    process.exit(1);
  }
  for await (const line of createInterface({ input: process.stdin })) {
    let answer;
    let close = false;
    let request;
    try {
      request = JSON.parse(line);
      close = request.command === "close";
      answer = {
        ok: true,
        ...(close ? {} : await run(page, origins, request)),
      };
    } catch (error) {
      answer = { ok: false, error: String(error.message).slice(0, 1024) };
    }
    // A download starts shortly after the command that causes it.
    if (!close && /"(click|navigate|evaluate)"/.test(line))
      await page.waitForTimeout(300).catch(() => {});
    // The host asks for a picture of the page after the command, for the model.
    // It is taken also after a failed command, and its failure changes nothing.
    if (!close && request?.view)
      await page
        .screenshot({ timeout: TIMEOUT })
        .then((data) => save(request.view, data))
        .catch(() => {});
    await downloads.settle(3000);
    const files = downloads.take();
    if (files.length) answer.downloads = files;
    if (downloads.running()) answer.downloading = downloads.running();
    process.stdout.write(JSON.stringify(answer) + "\n");
    if (close) break;
  }
  await browser.close();
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  await main(process.argv[2], process.argv[3], process.argv.slice(4));
}
