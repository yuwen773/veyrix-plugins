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

const supervised = document.body.dataset.runtime === "background";
document.querySelector(".subtitle").textContent = supervised
  ? "受监管版 · 启用后随登录启动，在后台按计划启动应用"
  : "前台版 · 仅支持手动启动，保存的计划不会自动执行";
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

let activePickerClose = null;
function closeActivePicker() {
  if (activePickerClose) {
    const close = activePickerClose;
    activePickerClose = null;
    close();
  }
}

document.addEventListener?.("pointerdown", (event) => {
  if (activePickerClose && !event.target?.closest?.(".time-picker")) {
    closeActivePicker();
  }
});

document.addEventListener?.("keydown", (event) => {
  if (event.key === "Escape" && activePickerClose) {
    closeActivePicker();
  }
});

function parseTimeLocal(value) {
  const match = /^(\d{2}):(\d{2})$/.exec(String(value || ""));
  if (!match) return { hour: 23, minute: 0 };
  const hour = Math.min(23, Math.max(0, Number(match[1])));
  const minute = Math.min(59, Math.max(0, Number(match[2])));
  return { hour, minute };
}

function formatTwo(num) {
  return String(num).padStart(2, "0");
}

function createTimePicker(initialValue, disabled, card) {
  let { hour, minute } = parseTimeLocal(initialValue);
  let open = false;

  const picker = document.createElement("div");
  picker.className = "time-picker";

  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.className = "time-trigger";
  trigger.disabled = disabled;

  const valueText = document.createElement("span");
  valueText.className = "time-value";
  valueText.textContent = `${formatTwo(hour)}:${formatTwo(minute)}`;

  const clockIcon = document.createElement("span");
  clockIcon.className = "time-icon";
  clockIcon.innerHTML =
    '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>';

  trigger.append(valueText, clockIcon);

  const popover = document.createElement("div");
  popover.className = "time-popover";
  popover.hidden = true;

  const columns = document.createElement("div");
  columns.className = "time-columns";

  const hourButtons = [];
  const minuteButtons = [];

  function syncSelection() {
    const formatted = `${formatTwo(hour)}:${formatTwo(minute)}`;
    valueText.textContent = formatted;
    picker.dataset.value = formatted;
    hourButtons.forEach((btn, idx) => {
      btn.dataset.selected = idx === hour ? "true" : "false";
    });
    minuteButtons.forEach((btn, idx) => {
      btn.dataset.selected = idx === minute ? "true" : "false";
    });
  }

  function buildColumn(label, count, buttons, onPick) {
    const col = document.createElement("div");
    col.className = "time-col";
    const head = document.createElement("div");
    head.className = "time-col-head";
    head.textContent = label;
    const list = document.createElement("div");
    list.className = "time-col-list";
    for (let i = 0; i < count; i += 1) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "time-option";
      btn.textContent = formatTwo(i);
      btn.addEventListener("click", () => {
        onPick(i);
        syncSelection();
      });
      buttons.push(btn);
      list.append(btn);
    }
    col.append(head, list);
    return { col, list };
  }

  const hourCol = buildColumn("时", 24, hourButtons, (val) => {
    hour = val;
  });
  const minuteCol = buildColumn("分", 60, minuteButtons, (val) => {
    minute = val;
  });
  columns.append(hourCol.col, minuteCol.col);

  const footer = document.createElement("div");
  footer.className = "time-popover-foot";
  const doneBtn = document.createElement("button");
  doneBtn.type = "button";
  doneBtn.className = "time-done";
  doneBtn.textContent = "完成";
  doneBtn.addEventListener("click", () => close());
  footer.append(doneBtn);

  popover.append(columns, footer);

  function close() {
    if (!open) return;
    open = false;
    popover.hidden = true;
    picker.dataset.open = "false";
    card.dataset.pickerOpen = "false";
    if (activePickerClose === close) activePickerClose = null;
  }

  function openMenu() {
    if (trigger.disabled) return;
    if (open) {
      close();
      return;
    }
    closeActivePicker();
    open = true;
    const rect = trigger.getBoundingClientRect?.();
    const spaceBelow = rect ? (window.innerHeight || 800) - rect.bottom : 400;
    popover.dataset.placement = rect && spaceBelow < 270 && rect.top > 260 ? "top" : "bottom";
    popover.hidden = false;
    picker.dataset.open = "true";
    card.dataset.pickerOpen = "true";
    activePickerClose = close;
    hourButtons[hour]?.scrollIntoView?.({ block: "center" });
    minuteButtons[minute]?.scrollIntoView?.({ block: "center" });
  }

  trigger.addEventListener("click", () => openMenu());
  syncSelection();
  picker.append(trigger, popover);

  return {
    element: picker,
    disabled,
    getValue: () => `${formatTwo(hour)}:${formatTwo(minute)}`,
  };
}

function render(snapshot) {
  closeActivePicker();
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

function scheduleHint(state) {
  if (!supervised) return "仅保存计划，不会自动启动";
  if (state === "enabled") return "后台按计划启动";
  if (state === "paused") return "已暂停，计划不会执行";
  return "启用后才会执行计划";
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
  const nextRunAt =
    supervised && snapshotState() === "enabled" && app.scheduleEnabled
      ? app.nextRunAt
      : null;
  next.textContent = app.scheduleEnabled
    ? `${scheduleHint(snapshotState())}${nextRunAt ? ` · 下次启动 ${formatTime(nextRunAt)}` : ""}`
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
  const timeDisabled = !canEdit || !app.installed || app.identity !== "verified";
  const time = createTimePicker(app.timeLocal || "23:00", timeDisabled, card);
  const save = document.createElement("button");
  save.type = "button";
  save.textContent = app.scheduleEnabled ? "保存时间" : "保存计划";
  save.disabled = time.disabled;
  save.addEventListener("click", async () => {
    closeActivePicker();
    await runAction(save, () =>
      invoke("remotedev.schedule.set", {
        appId: app.appId,
        enabled: true,
        timeLocal: time.getValue(),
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
  controls.append(time.element, save, clear, launch);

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
  if (!activePickerClose && !apps.contains(document.activeElement)) refresh();
}, 5000);
