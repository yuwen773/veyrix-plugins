const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const vm = require("node:vm");

const pluginId = "official.remote-dev-launcher";
const source = readFileSync(require.resolve("../ui/app.js"), "utf8");

async function openPage(response) {
  const elements = {};
  const create = () => ({
    dataset: {}, append() {}, addEventListener() {},
    replaceChildren(...children) { this.children = children; },
  });
  vm.runInNewContext(source, {
    document: {
      querySelector: id => elements[id] ??= create(),
      createElement: create,
    },
    setInterval() {},
    window: {
      __VEYRIX_PLUGIN_IDENTITY__: { pluginId, leaseToken: "test" },
      __TAURI_INTERNALS__: {
        async invoke(name, { request }) {
          assert.equal(name, "plugin_bridge_invoke");
          assert.equal(request.command, "remotedev.snapshot");
          assert.equal(request.claimedPluginId, pluginId);
          return { pluginId, command: request.command, ...response };
        },
      },
    },
  });
  await new Promise(resolve => setImmediate(resolve));
  return elements;
}

test("renders the snapshot from the host result envelope", async () => {
  const result = { state: "enabled", apps: [
    { appId: "t3-code", installed: true, identity: "verified" },
    { appId: "uu-remote", installed: false },
  ] };
  const page = await openPage({ result });
  assert.equal(page["#state-badge"].dataset.state, "enabled");
  assert.equal(page["#apps"].children.length, 2);
});

test("does not render mismatched response identities or commands", async () => {
  for (const mismatch of [{ pluginId: "other" }, { command: "other" }]) {
    const page = await openPage({ result: { state: "enabled", apps: [] }, ...mismatch });
    assert.equal(page["#apps"].children, undefined);
    assert.match(page["#notice"].textContent, /不匹配/);
  }
});
