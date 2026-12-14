export const PLUGIN_ID = 'official.traffic-monitor'

type BridgeResponse<T> = {
  pluginId: string
  command: string
  result: T
}

function identity() {
  const value = window.__VEYRIX_PLUGIN_IDENTITY__
  if (!value) throw new Error('宿主没有提供当前插件租约。')
  if (value.pluginId !== PLUGIN_ID) throw new Error('插件身份与当前页面不一致。')
  if (!value.leaseToken || !value.webviewLabel.startsWith('veyrix-plugin-')) {
    throw new Error('插件租约格式无效。')
  }
  return value
}

export async function pluginInvoke<T>(
  command: string,
  payload: Record<string, unknown> = {},
): Promise<T> {
  const invoke = window.__TAURI_INTERNALS__?.invoke
  if (!invoke) throw new Error('插件桥不可用。')
  const current = identity()
  const response = await invoke<BridgeResponse<T>>('plugin_bridge_invoke', {
    request: {
      leaseToken: current.leaseToken,
      claimedPluginId: current.pluginId,
      command,
      payload,
    },
  })
  if (response.pluginId !== current.pluginId || response.command !== command) {
    throw new Error('插件桥返回了不匹配的身份或命令。')
  }
  return response.result
}

export const traffic = {
  snapshot: () => pluginInvoke<TrafficSnapshot>('traffic.snapshot'),
  report: (start: number, end: number) =>
    pluginInvoke<TrafficReport>('traffic.report', { start, end }),
  configure: (threshold: number, clear = false) =>
    pluginInvoke<TrafficConfigureResult>('traffic.configure', {
      threshold,
      clear,
    }),
  pause: () => pluginInvoke<TrafficSnapshot>('traffic.pause'),
  resume: () => pluginInvoke<TrafficSnapshot>('traffic.resume'),
}

export type WorkerState = 'waiting_for_session' | 'running' | 'paused' | 'failed'
export type SnapshotState = WorkerState | 'unavailable'

export type TrafficSnapshot = {
  state: SnapshotState
  session_name: string
  session_running: boolean
  partial: boolean
  message: string
  pid: number
  started_at: number
  updated_at: number
  samples: number
  history_writes: number
  baseline_generation: number
  recent: Usage[]
}

export type Usage = {
  name: string
  up: number
  down: number
}

export type TrafficAlert = {
  minute: number
  name: string
  amount: number
  threshold: number
}

export type TrafficReport = {
  apps: Usage[]
  recent: Usage[]
  timeline: [number, number][]
  alerts: TrafficAlert[]
  threshold: number
  step: number
  partial: boolean
  message: string
}

export type TrafficConfigureResult = {
  configured: true
}
