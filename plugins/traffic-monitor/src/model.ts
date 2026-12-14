import type { TrafficReport, TrafficSnapshot, Usage } from './sdk'

const byteUnits = ['B', 'KiB', 'MiB', 'GiB', 'TiB'] as const

export function formatBytes(value: number | null | undefined) {
  if (value == null || !Number.isFinite(value) || value < 0) return '—'
  const index = Math.min(4, Math.floor(Math.log2(Math.max(1, value)) / 10))
  return `${(value / 1024 ** index).toFixed(index ? 1 : 0)} ${byteUnits[index]}`
}

export function formatRate(value: number | null | undefined) {
  return value == null ? '—' : `${formatBytes(value)}/s`
}

export function compactBytes(value: number) {
  const index = Math.min(4, Math.floor(Math.log2(Math.max(1, value)) / 10))
  const scaled = value / 1024 ** index
  return `${index && scaled < 10 ? scaled.toFixed(1) : scaled.toFixed(0)}${'BKMG T'[index]}`
}

export function total(usage: Pick<Usage, 'up' | 'down'>) {
  return usage.up + usage.down
}

export function selectRecent(report: TrafficReport | undefined) {
  if (!report) return null
  return [...report.recent].sort((left, right) => total(right) - total(left))
}

export function availableTotal(report: TrafficReport | undefined) {
  if (!report?.apps.length) return null
  return report.apps.reduce((sum, usage) => sum + total(usage), 0)
}

export type LiveRate = {
  time: number
  up: number
  down: number
}

export function snapshotRate(snapshot: TrafficSnapshot | null | undefined): LiveRate | null {
  if (
    !snapshot ||
    snapshot.state !== 'running' ||
    !Number.isFinite(snapshot.updated_at)
  ) {
    return null
  }
  return {
    time: snapshot.updated_at,
    up: snapshot.recent.reduce((sum, usage) => sum + usage.up, 0),
    down: snapshot.recent.reduce((sum, usage) => sum + usage.down, 0),
  }
}

export function appendLiveRate(
  previous: LiveRate[],
  previousSnapshot: TrafficSnapshot | null,
  snapshot: TrafficSnapshot,
) {
  const point = snapshotRate(snapshot)
  if (!point) return []
  const previousPoint = previous[previous.length - 1]
  if (
    !previousSnapshot ||
    previousSnapshot.state !== 'running' ||
    !previousPoint ||
    snapshot.pid !== previousSnapshot.pid ||
    point.time < previousPoint.time ||
    point.time - previousPoint.time > 8
  ) {
    return [point]
  }
  if (point.time === previousPoint.time) return previous
  return [
    ...previous.filter(item => point.time - item.time < 60),
    point,
  ]
}

export function stateLabel(state: string | undefined) {
  switch (state) {
    case 'running':
      return '正在采集'
    case 'paused':
      return '已暂停'
    case 'waiting_for_session':
      return '等待采集源'
    case 'failed':
      return '采集不可用'
    case 'unavailable':
      return 'Worker 不可用'
    default:
      return '正在读取'
  }
}
