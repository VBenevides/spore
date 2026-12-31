// Test double. It starts no browser.
export const chromium = {
  async launch(options) {
    const resolverOnly =
      options.args?.length === 1 &&
      options.args[0].startsWith("--host-resolver-rules=MAP ");
    if (!options.headless || !options.chromiumSandbox || !resolverOnly)
      throw new Error("unsafe launch options");
    let url = "about:blank";
    const page = {
      url: () => url,
      goto: async (next) => {
        url = next;
      },
      evaluate: async (text) =>
        text === "missing" ? undefined : JSON.parse(text),
      waitForTimeout: async () => {},
      waitForLoadState: async () => {},
      screenshot: async () => Buffer.from("png"),
      locator: (selector) => ({
        count: async () => ({ "#none": 0, ".two": 2 })[selector] ?? 1,
        innerText: async () =>
          selector === "#big" ? "é".repeat(40000) : "page text",
        click: async () => {},
        fill: async () => {},
        waitFor: async () => {},
      }),
    };
    return {
      newContext: async () => ({
        on: () => {},
        route: async () => {},
        routeWebSocket: async () => {},
        newPage: async () => page,
      }),
      close: async () => {},
    };
  },
};
