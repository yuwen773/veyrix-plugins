export {}

declare global {
  interface Window {
    __VEYRIX_PLUGIN_IDENTITY__?: Readonly<{
      pluginId: string
      leaseToken: string
      webviewLabel: string
    }>
    __TAURI_INTERNALS__?: {
      invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>
    }
  }
}
