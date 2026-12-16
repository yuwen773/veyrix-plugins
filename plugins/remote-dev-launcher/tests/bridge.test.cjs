const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const vm = require("node:vm");

const pluginId = "official.remote-dev-launcher";
const source = readFileSync(require.resolve("../ui/app.js"), "utf8");

async function openPage(response, runtime = "on_demand") {
  const elements = {};
  const create = () => ({
    dataset: {}, append(...children) { (this.children ??= []).push(...children); }, addEventListener() {},
    replaceChildren(...children) { this.children = children; },
  });
  vm.runInNewContext(source, {
    document: {
      body: { dataset: { runtime } },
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

test("shows the next scheduled run time for an enabled supervised plugin", async () => {
  const apps = [{ appId: "uu-remote", installed: true, identity: "verified",
    scheduleEnabled: true, timeLocal: "23:00",
    nextRunAt: "2026-12-16T23:00:00+08:00" }];
  const page = await openPage({ result: { state: "enabled", apps } }, "background");
  const body = page["#apps"].children[0].children[1];
  assert.match(body.children[1].textContent, /后台按计划启动/);
  assert.match(body.children[1].textContent, /下次启动/);
  assert.doesNotMatch(body.children[1].textContent, /未设置/);

  const paused = await openPage({ result: { state: "paused", apps } }, "background");
  const pausedBody = paused["#apps"].children[0].children[1];
  assert.equal(pausedBody.children[1].textContent, "已暂停，计划不会执行");
});

test("describes saved schedules according to the signed runtime and lifecycle", async () => {
  for (const [runtime, state, heading, hint] of [
    ["background", "enabled", /后台/, "后台按计划启动"],
    ["background", "paused", /后台/, "已暂停，计划不会执行"],
    ["background", "installed_disabled", /后台/, "启用后才会执行计划"],
    ["on_demand", "enabled", /仅支持手动启动/, "仅保存计划，不会自动启动"],
    ["on_demand", "paused", /仅支持手动启动/, "仅保存计划，不会自动启动"],
  ]) {
    const apps = [{ appId: "t3-code", installed: true, identity: "verified",
      scheduleEnabled: true, timeLocal: "18:50" }];
    const page = await openPage({ result: { state, apps } }, runtime);
    assert.match(page[".subtitle"].textContent, heading);
    const body = page["#apps"].children[0].children[1];
    assert.equal(body.children[1].textContent, hint);
  }
});
