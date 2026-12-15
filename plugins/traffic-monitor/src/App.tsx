import { useEffect, useRef, useState, type ReactNode } from 'react'
import {
  Activity,
  ArrowDown,
  ArrowUp,
  Bell,
  ChevronRight,
  CircleAlert,
  History,
  Pause,
  Play,
  RefreshCw,
  ShieldCheck,
  Trash2,
  X,
} from 'lucide-react'
import {
  Area,
  AreaChart,
  CartesianGrid,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts'
import {
  appendLiveRate,
  availableTotal,
  compactBytes,
  formatBytes,
  formatRate,
  selectRecent,
  stateLabel,
  total,
  type LiveRate,
} from './model'
import {
  traffic,
  type TrafficReport,
  type TrafficSnapshot,
  type Usage,
} from './sdk'
import { Button, Empty, Input, ScrollArea, SegmentedControl, Surface } from './ui'

const tabs = ['实时概览', '应用分析', '历史记录', '异常事件', '监控设置'] as const
type Tab = (typeof tabs)[number]
const tabItems = tabs.map(label => ({ value: label, label }))

const ranges = [
  ['近 5 分钟', '5 分钟', 5],
  ['近 1 小时', '1 小时', 60],
  ['近 24 小时', '24 小时', 1440],
  ['近 7 天', '7 天', 10080],
  ['近 30 天', '30 天', 43200],
] as const

const nowMinute = () => Math.floor(Date.now() / 60_000)
const formatDate = (minute: number) =>
  new Date(minute * 60_000).toLocaleString('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  })

function UsageHead() {
  return (
    <div className="usage-head" aria-hidden="true">
      <span>应用</span>
      <span>下载</span>
      <span>上传</span>
    </div>
  )
}

function Ranking({
  rows,
  live = false,
  head = true,
}: {
  rows: Usage[]
  live?: boolean
  head?: boolean
}) {
  const peak = Math.max(1, ...rows.map(total))
  if (!rows.length) {
    return (
      <Empty
        icon={<Activity size={22} />}
        title={live ? '当前没有可归属的应用活动' : '所选时段没有可用的应用记录'}
      >
        {live ? '有新连接经过 TUN 时会出现在这里。' : '换一个时段，或等待采集产生记录。'}
      </Empty>
    )
  }
  return (
    <div className="usage-table">
      {head && <UsageHead />}
      <ul>
        {rows.map(usage => (
          <li key={usage.name}>
            <span className="usage-name">
              <b title={usage.name}>{usage.name}</b>
              <i style={{ width: `${Math.max(2, (total(usage) / peak) * 100)}%` }} />
            </span>
            <span className="usage-number">
              {formatBytes(usage.down)}
              <small>{live ? '/s' : ''}</small>
            </span>
            <span className="usage-number">
              {formatBytes(usage.up)}
              <small>{live ? '/s' : ''}</small>
            </span>
          </li>
        ))}
      </ul>
    </div>
  )
}

function LiveConsole({
  rates,
  paused,
}: {
  rates: LiveRate[]
  paused: boolean
}) {
  const latest = rates[rates.length - 1]
  const current = rates[rates.length - 1]?.time ?? 0
  const points = rates.map(point => ({
    ago: Math.max(0, Math.round(current - point.time)),
    down: point.down,
    up: point.up,
  }))
  return (
    <Surface className="content-card console-card" variant="clear">
      <header className="console-head">
        <div className="console-title">
          <h2>受管应用收发参考</h2>
          <span className="console-tag">仅已归属</span>
          <p>按已归属到 TUN 的应用汇总，每 2 秒采样</p>
        </div>
        <div className="console-readings">
          <div className="reading" data-direction="down">
            <span>
              <ArrowDown size={13} /> 下载
            </span>
            <strong>{formatRate(latest?.down)}</strong>
            <small>
              {latest
                ? `采样于 ${new Date(latest.time * 1000).toLocaleTimeString('zh-CN', { hour12: false })}`
                : '等待采样'}
            </small>
          </div>
          <div className="reading" data-direction="up">
            <span>
              <ArrowUp size={13} /> 上传
            </span>
            <strong>{formatRate(latest?.up)}</strong>
            <small>{latest ? 'Worker 应用速率合计' : '等待采样'}</small>
          </div>
        </div>
      </header>
      <div className="console-chart">
        <div className="console-chart-head">
          <span>最近 60 秒 · 速率</span>
          <span className="legend">
            <i data-direction="down" /> 下载
            <i data-direction="up" /> 上传
          </span>
        </div>
        {points.length > 1 ? (
          <>
            <ResponsiveContainer width="100%" height={168}>
              <AreaChart data={points} margin={{ top: 8, right: 4, bottom: 0, left: 0 }}>
                <defs>
                  <linearGradient id="down-fill" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stopColor="var(--accent)" stopOpacity={0.18} />
                    <stop offset="100%" stopColor="var(--accent)" stopOpacity={0} />
                  </linearGradient>
                  <linearGradient id="up-fill" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stopColor="var(--up)" stopOpacity={0.16} />
                    <stop offset="100%" stopColor="var(--up)" stopOpacity={0} />
                  </linearGradient>
                </defs>
                <CartesianGrid vertical={false} stroke="var(--stroke)" strokeDasharray="3 5" />
                <XAxis dataKey="ago" hide />
                <YAxis
                  orientation="right"
                  width={52}
                  tickLine={false}
                  axisLine={false}
                  tick={{ fill: 'var(--muted)', fontSize: 11 }}
                  tickFormatter={(value: number) => compactBytes(value)}
                />
                <Tooltip
                  cursor={{ stroke: 'var(--stroke)', strokeWidth: 1 }}
                  labelFormatter={value => `${value} 秒前`}
                  formatter={(value, name) => [`${formatBytes(Number(value))}/s`, name]}
                  contentStyle={{
                    background: 'var(--panel)',
                    border: '1px solid var(--stroke)',
                    borderRadius: 12,
                    color: 'var(--ink)',
                    fontSize: 12,
                  }}
                />
                <Area
                  type="monotone"
                  dataKey="down"
                  name="下载"
                  stroke="var(--accent)"
                  strokeWidth={2}
                  fill="url(#down-fill)"
                  dot={false}
                  isAnimationActive={false}
                />
                <Area
                  type="monotone"
                  dataKey="up"
                  name="上传"
                  stroke="var(--up)"
                  strokeWidth={2}
                  fill="url(#up-fill)"
                  dot={false}
                  isAnimationActive={false}
                />
              </AreaChart>
            </ResponsiveContainer>
            <div className="console-axis">
              <span>60 秒前</span>
              <span>现在</span>
            </div>
          </>
        ) : (
          <div className="console-placeholder">
            <Activity size={20} />
            <span>{paused ? '恢复采集后会重新累计流量。' : '等待连续采样…'}</span>
          </div>
        )}
        <p className="console-note">只汇总已归属应用。未归属、过期或采集间断的数据不会补成零。</p>
      </div>
    </Surface>
  )
}

function RangeControl({
  value,
  onChange,
}: {
  value: number
  onChange: (next: number) => void
}) {
  return (
    <select
      className="range-select"
      value={value}
      aria-label="统计时段"
      onChange={event => onChange(Number(event.target.value))}
    >
      {ranges.map(([, label, minutes]) => (
        <option value={minutes} key={minutes}>
          {label}
        </option>
      ))}
    </select>
  )
}

function Shell({
  title,
  description,
  action,
  children,
}: {
  title: string
  description?: string
  action?: ReactNode
  children: ReactNode
}) {
  return (
    <Surface className="content-card" variant="clear">
      <header className="card-head">
        <div>
          <h2>{title}</h2>
          {description && <p>{description}</p>}
        </div>
        {action}
      </header>
      {children}
    </Surface>
  )
}

export default function App() {
  const [tab, setTab] = useState<Tab>('实时概览')
  const [range, setRange] = useState(60)
  const [slice, setSlice] = useState<[number, number] | null>(null)
  const [snapshot, setSnapshot] = useState<TrafficSnapshot | null>(null)
  const [report, setReport] = useState<TrafficReport>()
  const [rates, setRates] = useState<LiveRate[]>([])
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const [threshold, setThreshold] = useState('')
  const [confirmClear, setConfirmClear] = useState(false)
  const [busy, setBusy] = useState(false)
  const [version, setVersion] = useState(0)
  const previousSnapshot = useRef<TrafficSnapshot | null>(null)

  useEffect(() => {
    let stopped = false
    let timer = 0
    async function refresh() {
      try {
        const next = await traffic.snapshot()
        if (stopped) return
        setRates(current =>
          appendLiveRate(current, previousSnapshot.current, next),
        )
        previousSnapshot.current = next
        setSnapshot(next)
        document.title = '流量监控 · 已连接'
        setError('')
      } catch (reason) {
        if (stopped) return
        setSnapshot({
          state: 'unavailable',
          session_name: '',
          session_running: false,
          partial: true,
          message: '流量 Worker 暂不可用，不会把缺失数据写成零。',
          pid: 0,
          started_at: 0,
          updated_at: 0,
          samples: 0,
          history_writes: 0,
          baseline_generation: 0,
          recent: [],
        })
        setRates([])
        previousSnapshot.current = null
        document.title = '流量监控 · 不可用'
        setError(reason instanceof Error ? reason.message : String(reason))
      } finally {
        if (!stopped) timer = window.setTimeout(refresh, 2000)
      }
    }
    void refresh()
    return () => {
      stopped = true
      clearTimeout(timer)
    }
  }, [])

  useEffect(() => {
    let stopped = false
    let timer = 0
    setReport(undefined)
    async function refresh() {
      const end = slice?.[1] ?? nowMinute()
      const start =
        tab === '应用分析' || tab === '历史记录'
          ? slice?.[0] ?? end - range + 1
          : end
      try {
        const next = await traffic.report(start, end)
        if (stopped) return
        setReport(next)
        setError('')
      } catch (reason) {
        if (!stopped) setError(reason instanceof Error ? reason.message : String(reason))
      } finally {
        if (!stopped) timer = window.setTimeout(refresh, tab === '实时概览' ? 2000 : 10_000)
      }
    }
    void refresh()
    return () => {
      stopped = true
      clearTimeout(timer)
    }
  }, [range, slice, tab, version])

  async function mutate<T>(operation: () => Promise<T>, success: string) {
    if (busy) return
    setBusy(true)
    setError('')
    setNotice('')
    try {
      await operation()
      setNotice(success)
      setVersion(value => value + 1)
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
    } finally {
      setBusy(false)
    }
  }

  function inspect(start: number, end: number) {
    setSlice([start, Math.min(end, nowMinute())])
    setTab('应用分析')
  }

  function selectTab(next: Tab) {
    setTab(next)
    setSlice(null)
    setNotice('')
    setConfirmClear(false)
  }

  const recent = selectRecent(report)
  const recorded = availableTotal(report)
  const timelinePeak = Math.max(1, ...(report?.timeline.map(([, value]) => value) ?? []))
  const running = snapshot?.state === 'running'
  const paused = snapshot?.state === 'paused'
  const unavailable =
    !snapshot || snapshot.state === 'unavailable' || snapshot.state === 'failed'
  const state = stateLabel(snapshot?.state)

  return (
    <div className="plugin-stage">
      <div className="ambient-backdrop" data-glisse-backdrop aria-hidden="true">
        <div className="ambient-light" />
      </div>
      <main className="plugin-shell">
        <header className="plugin-header">
        <div>
          <h1>流量监控</h1>
          <p>按当前登录用户观察 TUN 应用流量与异常事件</p>
        </div>
        <div className="header-actions">
          <span className="state-pill" data-tone={running ? 'live' : paused ? 'paused' : 'idle'}>
            {state}
          </span>
          {running ? (
            <Button
              size="sm"
              icon={<Pause size={14} />}
              disabled={busy}
              onClick={() => void mutate(traffic.pause, '流量采集已暂停。')}
            >
              暂停
            </Button>
          ) : (
            <Button
              size="sm"
              icon={<Play size={14} />}
              disabled={busy || unavailable}
              onClick={() => void mutate(traffic.resume, '已从新的基线恢复采集。')}
            >
              恢复
            </Button>
          )}
          <Button
            size="sm"
            icon={<RefreshCw size={14} />}
            disabled={busy}
            onClick={() => setVersion(value => value + 1)}
          >
            刷新
          </Button>
        </div>
      </header>

      <div className="traffic-toolbar">
        <SegmentedControl
          aria-label="流量监控页面"
          size="sm"
          value={tab}
          items={tabItems}
          onValueChange={value => selectTab(value as Tab)}
        />
        <span className="scope">
          <ShieldCheck size={13} /> TUN / IPv4 TCP · 当前用户
        </span>
      </div>

      {error && (
        <div className="notice warning" role="alert">
          {error}
        </div>
      )}
      {snapshot?.message && (
        <div className="notice info" role="status">
          {snapshot.message}
        </div>
      )}
      {(snapshot?.partial || report?.partial) && (
        <p className="partial">
          <CircleAlert size={14} /> 本轮存在未归属或采集间断，数值只覆盖已确认部分。
        </p>
      )}
      {notice && (
        <div className="notice good" role="status">
          {notice}
        </div>
      )}

      {!report ? (
        <div className="skeleton" aria-busy="true" aria-label="正在读取流量记录">
          <span />
          <span />
          <span />
        </div>
      ) : (
        <>
          {tab === '实时概览' && (
            <section className="overview-grid">
              <LiveConsole rates={rates} paused={paused || unavailable} />
              <Shell title="应用实时速率" description="按程序文件名合并，约每 2 秒刷新">
                <Ranking rows={recent ?? []} live />
                <footer className="card-foot">
                  <span>
                    当前活跃 <strong>{recent?.length ?? 0}</strong> 个应用
                  </span>
                  <Button size="sm" onClick={() => selectTab('应用分析')}>
                    查看完整用量
                  </Button>
                </footer>
              </Shell>
            </section>
          )}

          {(tab === '应用分析' || tab === '历史记录') && (
            <Shell
              title={tab === '应用分析' ? '应用用量' : '历史记录'}
              description={
                tab === '应用分析'
                  ? '所选时段内按程序文件名合并的累计收发'
                  : `只列出有记录的${report.step === 1 ? '分钟' : '小时'}。缺失时段不计为零。`
              }
              action={
                <RangeControl
                  value={range}
                  onChange={value => {
                    setRange(value)
                    setSlice(null)
                  }}
                />
              }
            >
              <div className="range-summary">
                {slice ? (
                  <span className="slice-chip">
                    {formatDate(slice[0])} 至 {formatDate(slice[1])}
                    <button type="button" aria-label="取消筛选" onClick={() => setSlice(null)}>
                      <X size={12} />
                    </button>
                  </span>
                ) : (
                  <span>统计时段 · {ranges.find(([, , value]) => value === range)?.[0]}</span>
                )}
                <span>
                  已记录 <strong>{recorded == null ? '—' : formatBytes(recorded)}</strong>
                </span>
              </div>
              {tab === '应用分析' ? (
                report.apps.length ? (
                  <>
                    <UsageHead />
                    <ScrollArea className="list-scroll">
                      <Ranking rows={report.apps} head={false} />
                    </ScrollArea>
                  </>
                ) : (
                  <Empty icon={<Activity size={22} />} title="所选时段没有可用的应用记录">
                    换一个时段，或等待采集产生记录。
                  </Empty>
                )
              ) : report.timeline.length ? (
                <ScrollArea className="list-scroll">
                  <ul className="history-list">
                    {report.timeline.map(([minute, amount]) => (
                      <li key={minute}>
                        <button
                          type="button"
                          onClick={() =>
                            inspect(Math.max(minute, nowMinute() - range + 1), minute + report.step - 1)
                          }
                        >
                          <span>{formatDate(minute)}</span>
                          <i className="history-bar">
                            <b style={{ width: `${Math.max(2, (amount / timelinePeak) * 100)}%` }} />
                          </i>
                          <strong>{formatBytes(amount)}</strong>
                          <ChevronRight size={14} />
                        </button>
                      </li>
                    ))}
                  </ul>
                </ScrollArea>
              ) : (
                <Empty icon={<History size={22} />} title="所选时段暂无记录">
                  只有实际发生流量的{report.step === 1 ? '分钟' : '小时'}会出现在这里。
                </Empty>
              )}
            </Shell>
          )}

          {tab === '异常事件' && (
            <Shell
              title="近期大流量提醒"
              description="最近 5 个自然分钟内，单个应用收发合计达到阈值时记录并通知"
              action={
                report.alerts.length ? (
                  <span className="count-badge">{report.alerts.length} 条</span>
                ) : undefined
              }
            >
              {report.alerts.length ? (
                <ul className="alert-list">
                  {report.alerts.map(alert => (
                    <li key={alert.minute}>
                      <button
                        type="button"
                        onClick={() => inspect(alert.minute - 4, alert.minute)}
                      >
                        <span className="alert-icon">
                          <Bell size={15} />
                        </span>
                        <span>
                          <strong>{alert.name}</strong>
                          <small>
                            {formatDate(alert.minute)} · 5 分钟阈值 {alert.threshold} MiB
                          </small>
                        </span>
                        <b>{formatBytes(alert.amount)}</b>
                        <ChevronRight size={14} />
                      </button>
                    </li>
                  ))}
                </ul>
              ) : (
                <Empty icon={<Bell size={22} />} title="暂无大流量提醒">
                  达到阈值后会在这里留痕。
                </Empty>
              )}
            </Shell>
          )}

          {tab === '监控设置' && (
            <>
              <Shell
                title="单个应用大流量提醒"
                description="最近 5 个自然分钟内收发合计达到阈值时记录用量最高的应用。全局冷却 15 分钟。"
                action={
                  <span className="count-badge">
                    {report.threshold ? `当前 ${report.threshold} MiB` : '已关闭'}
                  </span>
                }
              >
                <div className="setting-row">
                  <Input
                    type="number"
                    min={0}
                    max={1048576}
                    placeholder="输入新阈值"
                    trailing="MiB"
                    aria-label="提醒阈值 MiB"
                    size="sm"
                    value={threshold}
                    onValueChange={setThreshold}
                  />
                  <Button
                    variant="filled"
                    size="sm"
                    disabled={
                      busy ||
                      !threshold ||
                      !Number.isInteger(Number(threshold)) ||
                      Number(threshold) < 0 ||
                      Number(threshold) > 1048576
                    }
                    onClick={() =>
                      void mutate(
                        () => traffic.configure(Number(threshold)),
                        '预警设置已保存。',
                      )
                    }
                  >
                    保存阈值
                  </Button>
                  <span>填 0 关闭提醒</span>
                </div>
              </Shell>
              <Shell
                title="本机数据"
                description="清除后无法恢复；不会卸载插件或停止采集。"
              >
                {!confirmClear ? (
                  <Button
                    size="sm"
                    icon={<Trash2 size={14} />}
                    disabled={busy}
                    onClick={() => setConfirmClear(true)}
                  >
                    清除历史与提醒
                  </Button>
                ) : (
                  <div className="confirm-row">
                    <span>确认清除全部应用历史和异常记录？</span>
                    <Button size="sm" onClick={() => setConfirmClear(false)}>
                      取消
                    </Button>
                    <Button
                      size="sm"
                      variant="filled"
                      disabled={busy}
                      onClick={() =>
                        void mutate(
                          () => traffic.configure(0, true),
                          '本地历史与异常记录已清除。',
                        )
                      }
                    >
                      确认清除
                    </Button>
                  </div>
                )}
              </Shell>
            </>
          )}
        </>
      )}
      </main>
    </div>
  )
}
