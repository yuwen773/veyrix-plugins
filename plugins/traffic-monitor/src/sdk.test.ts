import { afterEach, describe, expect, it, vi } from 'vitest'
import { PLUGIN_ID, traffic } from './sdk'

const identity = {
  pluginId: PLUGIN_ID,
  leaseToken: 'lease-token',
  webviewLabel: 'veyrix-plugin-official:traffic-monitor',
}

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('plugin bridge SDK', () => {
  it('uses only plugin_bridge_invoke with the injected identity', async () => {
    const invoke = vi.fn().mockResolvedValue({
      pluginId: PLUGIN_ID,
      command: 'traffic.report',
      result: {},
    })
    vi.stubGlobal('window', {
      __VEYRIX_PLUGIN_IDENTITY__: identity,
      __TAURI_INTERNALS__: { invoke },
    })

    await traffic.report(120, 180)

    expect(invoke).toHaveBeenCalledWith('plugin_bridge_invoke', {
      request: {
        leaseToken: identity.leaseToken,
        claimedPluginId: identity.pluginId,
        command: 'traffic.report',
        payload: { start: 120, end: 180 },
      },
    })
  })

  it('rejects a mismatched injected plugin identity before invoking', async () => {
    const invoke = vi.fn()
    vi.stubGlobal('window', {
      __VEYRIX_PLUGIN_IDENTITY__: {
        ...identity,
        pluginId: 'official.other-plugin',
      },
      __TAURI_INTERNALS__: { invoke },
    })

    await expect(traffic.snapshot()).rejects.toThrow('插件身份与当前页面不一致')
    expect(invoke).not.toHaveBeenCalled()
  })

  it('rejects a bridge response for another command', async () => {
    const invoke = vi.fn().mockResolvedValue({
      pluginId: PLUGIN_ID,
      command: 'traffic.report',
      result: {},
    })
    vi.stubGlobal('window', {
      __VEYRIX_PLUGIN_IDENTITY__: identity,
      __TAURI_INTERNALS__: { invoke },
    })

    await expect(traffic.snapshot()).rejects.toThrow('不匹配的身份或命令')
  })
})
