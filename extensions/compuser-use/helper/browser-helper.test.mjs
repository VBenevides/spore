import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  mkdtempSync,
  readdirSync,
  readFileSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  allowed,
  blockedHosts,
  fileName,
  guard,
  keeper,
} from "./browser-helper.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const origins = ["http://127.0.0.1:8000"];

function session(
  commands,
  module = path.join(here, "fake-playwright.mjs"),
  cwd = mkdtempSync(path.join(tmpdir(), "helper-")),
) {
  const input = commands
    .map((command) => JSON.stringify(command) + "\n")
    .join("");
  const result = spawnSync(
    process.execPath,
    [path.join(here, "browser-helper.mjs"), module, "/fake/shell", ...origins],
    { cwd, input, encoding: "utf8" },
  );
  return {
    ...result,
    cwd,
    answers: result.stdout
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line)),
  };
}

test("origin policy", () => {
  assert.ok(allowed("http://127.0.0.1:8000/a", origins));
  for (const raw of [
    "http://127.0.0.1:8001/",
    "file:///etc/hosts",
    "http://u:p@127.0.0.1:8000/",
    "http://169.254.169.254/",
    "bad",
  ]) {
    assert.ok(!allowed(raw, origins), raw);
  }
});

test("requests and redirects are checked", async () => {
  const route = (
    url,
    status,
    { navigation = true, method = "GET", location } = {},
  ) => {
    const log = [];
    return {
      log,
      request: () => ({
        url: () => url,
        isNavigationRequest: () => navigation,
        method: () => method,
      }),
      abort: async () => log.push("abort"),
      fetch: async (options) => {
        assert.equal(options.maxRedirects, 0);
        return { status: () => status, headers: () => ({ location }) };
      },
      fulfill: async (reply) => log.push(reply.body ? reply.body : "fulfill"),
    };
  };
  const cases = [
    [route(origins[0], 200), /^fulfill$/],
    [route(origins[0], 304), /^fulfill$/],
    [route("https://other/", 200), /^abort$/],
    [
      route(origins[0], 302, { location: "/next?a=1&b=2" }),
      /url=http:\/\/127\.0\.0\.1:8000\/next\?a=1&amp;b=2"/,
    ],
    [route(origins[0], 302, { location: "https://other/" }), /^abort$/],
    [
      route(origins[0], 302, { location: "/next", navigation: false }),
      /^abort$/,
    ],
    [route(origins[0], 307, { location: "/next", method: "POST" }), /^abort$/],
  ];
  for (const [fake, want] of cases) {
    await guard(fake, origins);
    assert.match(fake.log.join(), want);
  }
  assert.ok(allowed("https://example.com/", ["*"]));
  assert.ok(!allowed("http://169.254.169.254/", ["*"]));
  assert.ok(!allowed("https://[::ffff:169.254.169.254]/", ["*"]));
  // Both AWS IPv6 credential services, in short and long form.
  assert.ok(!allowed("https://[fd00:ec2::23]/", ["*"]));
  assert.ok(!allowed("https://[fd00:0ec2:0:0:0:0:0:254]/", ["*"]));
});

test("downloads are new private files with safe names", async () => {
  const folder = mkdtempSync(path.join(tmpdir(), "downloads-"));
  const source = path.join(
    mkdtempSync(path.join(tmpdir(), "artifact-")),
    "data",
  );
  writeFileSync(source, "body", { mode: 0o755 });
  const results = async (target, url, name) => {
    const downloads = keeper(target, origins);
    let start;
    downloads.watch({
      on: (_, handler) => {
        start = handler;
      },
    });
    for (let i = 0; i < 2; i++)
      start({
        url: () => url,
        suggestedFilename: () => name,
        path: async () => source,
        delete: async () => {},
      });
    await downloads.settle(1000);
    return downloads.take();
  };
  const saved = await results(folder, origins[0] + "/f", "../../.env");
  assert.deepEqual(
    saved
      .map((file) => path.basename(file.path))
      .sort((a, b) => a.localeCompare(b)),
    ["env", "env-1"],
  );
  assert.equal(statSync(path.join(folder, "env")).mode & 0o777, 0o600);
  for (const [target, url, want] of [
    [folder, "https://other/f", /not allowed/],
    [folder, "file:///etc/hosts", /not allowed/],
    [undefined, origins[0], /enable Browser downloads/],
  ]) {
    assert.match((await results(target, url, "x"))[0].error, want);
  }
  assert.equal(readdirSync(folder).length, 2);
  assert.equal(fileName(".."), "download");
  assert.equal(fileName("a".repeat(300) + ".pdf").length, 104);
  assert.equal(fileName("server.PEM"), "server.PEM.download");
  assert.equal(fileName(".id_rsa"), "download-id_rsa");
  assert.ok(blockedHosts(["*"]).includes("MAP 169.254.* ~NOTFOUND"));
  assert.equal(blockedHosts([]), "--host-resolver-rules=MAP * ~NOTFOUND");
  assert.ok(!allowed("https://metadata.google.internal./", ["*"]));
});

test("commands answer one line each", () => {
  const { answers, cwd, status } = session([
    { command: "navigate", url: origins[0] + "/" },
    { command: "navigate", url: "https://other/" },
    { command: "click", selector: "#none" },
    { command: "click", selector: ".two" },
    { command: "evaluate", text: "null" },
    { command: "evaluate", text: "false" },
    { command: "evaluate", text: "missing" },
    { command: "read", selector: "#big" },
    { command: "screenshot", path: "shot.png" },
    { command: "screenshot", path: "shot.png" },
    { command: "screenshot", path: "../shot.png" },
    { command: "upload" },
    { command: "close" },
    { command: "read" },
  ]);
  assert.equal(status, 0);
  assert.deepEqual(
    answers.map((answer) => answer.ok),
    [
      true,
      false,
      false,
      false,
      true,
      true,
      true,
      true,
      true,
      false,
      false,
      false,
      true,
    ],
  );
  assert.equal(answers[4].value, null);
  assert.equal(answers[5].value, false);
  assert.ok(!("value" in answers[6]));
  assert.ok(answers[7].truncated);
  assert.equal(readFileSync(path.join(cwd, "shot.png"), "utf8"), "png");
});

test("screenshot refuses a directory link out of the workspace", () => {
  const cwd = mkdtempSync(path.join(tmpdir(), "helper-"));
  symlinkSync(
    mkdtempSync(path.join(tmpdir(), "outside-")),
    path.join(cwd, "out"),
  );
  const { answers } = session(
    [{ command: "screenshot", path: "out/a.png" }],
    undefined,
    cwd,
  );
  assert.equal(answers[0].ok, false);
});

test("a view is a picture after the command, also after a failed one", () => {
  const { cwd, answers } = session([
    { command: "click", selector: "#none", view: "view.png" },
  ]);
  assert.equal(answers[0].ok, false);
  assert.equal(readFileSync(path.join(cwd, "view.png"), "utf8"), "png");
});

test("a missing engine fails without an answer", () => {
  const result = session([{ command: "read" }], "/nonexistent/playwright.mjs");
  assert.equal(result.status, 1);
  assert.equal(result.stdout, "");
  assert.match(result.stderr, /cannot start/);
});
