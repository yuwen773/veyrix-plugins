const identity = window.__VEYRIX_PLUGIN_IDENTITY__;
const tauri = window.__TAURI_INTERNALS__;
const stateNames = {
  installed_disabled: "已安装 · 未启用",
  enabled: "已启用",
  paused: "已暂停",
  updating: "更新中",
  uninstalling: "卸载中",
  incompatible: "不兼容",
};
const healthNames = {
  autostart_unavailable: "登录自启动不可用；当前会话仍可调度。",
  worker_restart_exhausted: "后台 Worker 重启次数已耗尽，调度已停止。",
  supervisor_unavailable: "后台 supervisor 不可用，调度已停止。",
  update_recovery_required: "更新中断且无法判定阶段，需要修复或回退。",
  data_corrupt: "配置或执行记录损坏，自动调度已停止。",
  incompatible_data: "数据版本不兼容，需要升级插件或宿主。",
};
const resultNames = {
  launched: "已启动",
  already_running: "已在运行",
  missed: "已错过补启动窗口",
  failed: "启动失败",
  identity_unverified: "无法确认应用身份，未启动",
  blocked: "本次触发未执行",
};
const errorNames = {
  lifecycle_disabled: "插件尚未启用",
  lifecycle_paused: "插件已暂停",
  lifecycle_updating: "插件正在更新",
  lifecycle_uninstalling: "插件正在卸载",
  lifecycle_incompatible: "插件与宿主不兼容",
  lifecycle_epoch_changed: "生命周期已变化，本次启动已取消",
  config_changed: "计划已变化，本次启动已取消",
  occurrence_consumed: "该时间点已经处理",
  attempt_in_progress: "上一次启动结果仍在核对中",
  clock_moved_backwards: "系统时间已回拨，本次启动已取消",
  claim_busy: "另一个启动正在进行",
  claim_unavailable: "启动互斥锁不可用",
  lifecycle_gate_busy: "生命周期锁正忙",
  lifecycle_gate_unavailable: "生命周期锁不可用",
  data_corrupt: "配置或执行记录损坏",
  incompatible_data: "数据版本不兼容",
  app_not_installed: "应用未安装",
  process_create_failed: "进程创建失败",
  storage_write_failed: "执行记录写入失败",
  identity_io_failed: "应用身份读取失败",
  path_outside_install_root: "应用路径不在安装目录内",
  path_reparse_point: "应用路径包含重解析点",
  file_name_mismatch: "应用文件名不匹配",
  file_not_found: "应用文件不存在",
  file_identity_changed: "应用文件在校验后发生变化",
  signature_untrusted: "应用签名不受信任",
  signer_mismatch: "应用签名者不匹配",
  leader_not_acquired: "当前会话不是调度 leader",
};
const diagnosticNames = {
  lifecycle_corrupt: "生命周期状态损坏，已停止自动调度。",
  lifecycle_unavailable: "无法读取生命周期状态。",
  lifecycle_invalid: "生命周期状态格式无效。",
  config_corrupt: "启动时间配置损坏，已停止自动调度。",
  config_corrupt_backup_available: "启动时间配置损坏，存在可恢复备份。",
  config_unavailable: "无法读取启动时间配置。",
  config_invalid: "启动时间配置格式无效。",
  executions_corrupt: "执行记录损坏，已停止自动调度。",
  executions_corrupt_backup_available: "执行记录损坏，存在可恢复备份。",
  executions_unavailable: "无法读取执行记录。",
  executions_invalid: "执行记录格式无效。",
};

const badge = document.querySelector("#state-badge");
const notice = document.querySelector("#notice");
const apps = document.querySelector("#apps");
const generated = document.querySelector("#generated");

function showNotice(message, tone = "warning") {
  notice.hidden = !message;
  notice.textContent = message || "";
  notice.dataset.tone = tone;
}

async function invoke(command, payload = {}) {
  if (identity?.pluginId !== "official.remote-dev-launcher" || !identity.leaseToken || !tauri?.invoke) {
    throw new Error("插件桥接尚未就绪，请在 Veyrix 插件页面中打开。");
  }
  const response = await tauri.invoke("plugin_bridge_invoke", {
    request: {
      leaseToken: identity.leaseToken,
      claimedPluginId: identity.pluginId,
      command,
      payload,
    },
  });
  if (response?.pluginId !== identity.pluginId || response.command !== command) {
    throw new Error("插件响应身份或命令不匹配");
  }
  return response.result;
}

function formatTime(value) {
  if (!value) return "未设置";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function identityLabel(app) {
  if (app.identity === "verified") return "身份已确认";
  if (app.identity === "unverified") return "身份无法确认";
  return "未检测到安装";
}

function diagnosticLabel(code) {
  if (diagnosticNames[code]) return diagnosticNames[code];
  if (code.startsWith("lifecycle_incompatible:")) {
    return `生命周期数据版本 ${code.split(":")[1]} 不兼容，需要升级。`;
  }
  if (code.startsWith("config_incompatible:")) {
    return `配置数据版本 ${code.split(":")[1]} 不兼容，需要升级。`;
  }
  if (code.startsWith("executions_incompatible:")) {
    return `执行记录数据版本 ${code.split(":")[1]} 不兼容，需要升级。`;
  }
  if (code.startsWith("uu_registry_error:")) {
    return "UU远程注册表读取失败，已尝试默认安装路径。";
  }
  if (code.startsWith("t3_registry_error:")) {
    return "T3 Code 注册表读取失败，已尝试默认安装路径。";
  }
  return code;
}

function errorLabel(code) {
  return errorNames[code] || code;
}

function render(snapshot) {
  badge.textContent = stateNames[snapshot.state] || snapshot.state;
  badge.dataset.state = snapshot.state;
  const health = snapshot.health || [];
  const diagnostics = snapshot.diagnostics || [];
  showNotice(
    [
      ...health.map((flag) => healthNames[flag] || flag),
      ...diagnostics.map(diagnosticLabel),
    ].join(" "),
    health.includes("data_corrupt") ? "error" : "warning",
  );
  generated.textContent = `最近刷新：${formatTime(snapshot.generatedAt)}`;
  apps.replaceChildren(...snapshot.apps.map(renderApp));
}

function renderApp(app) {
  const card = document.createElement("article");
  card.className = "card";
  card.dataset.app = app.appId;

  const header = document.createElement("div");
  header.className = "card-head";
  const avatar = document.createElement("div");
  avatar.className = "avatar";
  const icon = document.createElement("img");
  icon.src =
    app.appId === "uu-remote"
      ? "./icons/uu-remote.svg"
      : "./icons/t3-code.svg";
  icon.alt = "";
  icon.width = 24;
  icon.height = 24;
  avatar.append(icon);
  const title = document.createElement("div");
  const name = document.createElement("h2");
  name.textContent = app.displayName;
  const meta = document.createElement("p");
  meta.className = "meta";
  meta.textContent = [
    app.installed ? "已安装" : "未检测到安装",
    app.running ? "运行中" : "未运行",
    identityLabel(app),
  ].join(" · ");
  title.append(name, meta);
  header.append(avatar, title);

  const body = document.createElement("div");
  body.className = "card-body";
  const schedule = document.createElement("p");
  schedule.className = "schedule";
  schedule.textContent = app.scheduleEnabled
    ? `已保存每天 ${app.timeLocal} 的计划`
    : "尚未保存计划";
  const next = document.createElement("p");
  next.className = "meta";
  next.textContent = app.scheduleEnabled
    ? `自动执行尚未开放`
    : "可设置一个每日时间点";
  const last = document.createElement("p");
  last.className = "meta";
  last.textContent = app.lastResult
    ? `上次：${resultNames[app.lastResult] || app.lastResult}${
        app.lastErrorCode ? `（${errorLabel(app.lastErrorCode)}）` : ""
      }`
    : "上次：尚未启动";
  body.append(schedule, next, last);
  const controls = document.createElement("div");
  controls.className = "controls";
  const canEdit = snapshotState() === "enabled" || snapshotState() === "paused";
  const time = document.createElement("input");
  time.type = "time";
  time.value = app.timeLocal || "23:00";
  time.disabled = !canEdit || !app.installed || app.identity !== "verified";
  const save = document.createElement("button");
  save.type = "button";
  save.textContent = app.scheduleEnabled ? "保存时间" : "保存计划";
  save.disabled = time.disabled;
  save.addEventListener("click", async () => {
    await runAction(save, () =>
      invoke("remotedev.schedule.set", {
        appId: app.appId,
        enabled: true,
        timeLocal: time.value,
      }),
    );
  });
  const clear = document.createElement("button");
  clear.type = "button";
  clear.className = "ghost";
  clear.textContent = "清除计划";
  clear.disabled = !canEdit || !app.scheduleEnabled;
  clear.addEventListener("click", async () => {
    await runAction(clear, () =>
      invoke("remotedev.schedule.clear", { appId: app.appId }),
    );
  });
  const launch = document.createElement("button");
  launch.type = "button";
  launch.className = "secondary";
  launch.textContent = "立即启动";
  launch.disabled =
    !app.installed || app.identity !== "verified" || snapshotState() !== "enabled";
  launch.addEventListener("click", async () => {
    await runAction(
      launch,
      () => invoke("remotedev.launch.now", { appId: app.appId }),
      describeLaunch,
    );
  });
  controls.append(time, save, clear, launch);

  if (app.identityReason) {
    const reason = document.createElement("p");
    reason.className = "reason";
    reason.textContent = `技术原因：${errorLabel(app.identityReason)}`;
    body.append(reason);
  }
  if (app.identity === "unverified") {
    const repair = document.createElement("p");
    repair.className = "reason";
    repair.textContent = `检测到安装，但无法确认启动程序身份。请从官方渠道重新安装或修复 ${app.displayName}。`;
    body.append(repair);
    body.append(renderInstallHelp(app, true));
  } else if (!app.installed) {
    const missing = document.createElement("p");
    missing.className = "reason";
    missing.textContent = `未检测到安装。请先安装 ${app.displayName}。`;
    body.append(missing);
    body.append(renderInstallHelp(app, false));
  }

  card.append(header, body, controls);
  return card;
}

function renderInstallHelp(app, repair) {
  const details = document.createElement("details");
  details.className = "install-help";
  const summary = document.createElement("summary");
  summary.textContent = repair ? "查看修复说明" : "查看安装说明";
  const text = document.createElement("p");
  text.className = "meta";
  text.textContent = `请从 ${app.displayName} 官方渠道获取安装包，完成安装或修复后刷新本页；插件不会自动下载或更新应用。`;
  details.append(summary, text);
  return details;
}

let currentState = null;
function snapshotState() {
  return currentState;
}

function describeLaunch(result) {
  if (!result || !result.result) return "";
  const label = resultNames[result.result] || result.result;
  return result.errorCode
    ? `${label}：${errorLabel(result.errorCode)}`
    : label;
}

function resultTone(result) {
  if (!result || !result.result) return "info";
  if (result.result === "launched" || result.result === "already_running") {
    return "info";
  }
  return result.result === "blocked" ? "warning" : "error";
}

async function runAction(button, action, describe) {
  button.disabled = true;
  try {
    const result = await action();
    await refresh();
    if (describe) {
      const message = describe(result);
      if (message) showNotice(message, resultTone(result));
    }
    return result;
  } catch (error) {
    showNotice(error.message || String(error), "error");
    return null;
  } finally {
    button.disabled = false;
  }
}

async function refresh() {
  try {
    const snapshot = await invoke("remotedev.snapshot");
    currentState = snapshot.state;
    render(snapshot);
  } catch (error) {
    showNotice(error.message || String(error), "error");
    badge.textContent = "不可用";
  }
}

refresh();
setInterval(() => {
  if (!apps.contains(document.activeElement)) refresh();
}, 5000);
