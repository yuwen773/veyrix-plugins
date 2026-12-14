import { describe, expect, it } from 'vitest'
import {
  appendLiveRate,
  availableTotal,
  formatBytes,
  formatRate,
  snapshotRate,
  stateLabel,
} from './model'
import type { TrafficReport, TrafficSnapshot } from './sdk'

function snapshot(
  value: Partial<TrafficSnapshot> = {},
): TrafficSnapshot {
  return {
    state: 'running',
    session_name: 'Veyrix-Traffic',
    session_running: true,
    partial: false,
    message: '',
    pid: 4,
    started_at: 1,
    updated_at: 12,
    samples: 1,
    history_writes: 1,
    baseline_generation: 1,
    recent: [
      { name: 'browser.exe', up: 100, down: 200 },
      { name: 'chat.exe', up: 50, down: 25 },
    ],
    ...value,
  }
}

describe('traffic presentation model', () => {
  it('keeps unavailable and zero values distinct', () => {
    expect(formatBytes(null)).toBe('—')
    expect(formatBytes(0)).toBe('0 B')
    expect(formatRate(undefined)).toBe('—')
    expect(availableTotal(undefined)).toBeNull()
    expect(
      availableTotal({
        apps: [],
        recent: [],
        timeline: [],
        alerts: [],
        threshold: 0,
        step: 1,
        partial: false,
        message: '',
      } as TrafficReport),
    ).toBeNull()
  })

  it('derives live chart rates from Worker application rates', () => {
    expect(snapshotRate(snapshot())).toEqual({
      time: 12,
      up: 150,
      down: 225,
    })
    expect(snapshotRate(snapshot({ state: 'waiting_for_session' }))).toBeNull()
    expect(snapshotRate(snapshot({ state: 'unavailable' }))).toBeNull()
  })

  it('resets live history across process restarts and stale samples', () => {
    const first = snapshot({ updated_at: 10 })
    const second = snapshot({ updated_at: 12 })
    expect(appendLiveRate([], first, second)).toEqual([
      { time: 12, up: 150, down: 225 },
    ])
    expect(appendLiveRate([], first, snapshot({ updated_at: 12, pid: 5 }))).toEqual([
      { time: 12, up: 150, down: 225 },
    ])
    expect(appendLiveRate([], first, snapshot({ updated_at: 20 }))).toEqual([
      { time: 20, up: 150, down: 225 },
    ])
    expect(appendLiveRate([], first, snapshot({ state: 'paused' }))).toEqual([])
  })

  it('names unavailable states without presenting them as zero usage', () => {
    expect(stateLabel('unavailable')).toBe('Worker 不可用')
    expect(stateLabel('waiting_for_session')).toBe('等待采集源')
    expect(stateLabel(undefined)).toBe('正在读取')
  })
})
