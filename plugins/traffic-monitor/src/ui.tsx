import type {
  ButtonHTMLAttributes,
  HTMLAttributes,
  InputHTMLAttributes,
  ReactNode,
} from 'react'

export function Surface({
  className = '',
  ...props
}: HTMLAttributes<HTMLDivElement>) {
  return <div className={`surface ${className}`.trim()} {...props} />
}

export function Button({
  variant,
  size,
  icon,
  children,
  className = '',
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: 'filled'
  size?: 'sm' | 'md'
  icon?: ReactNode
}) {
  return (
    <button
      type="button"
      className={`button${variant === 'filled' ? ' filled' : ''}${size === 'sm' ? ' small' : ''} ${className}`.trim()}
      {...props}
    >
      {icon}
      <span>{children}</span>
    </button>
  )
}

export function Input({
  trailing,
  className = '',
  ...props
}: InputHTMLAttributes<HTMLInputElement> & { trailing?: string }) {
  return (
    <label className={`input-shell ${className}`.trim()}>
      <input {...props} />
      {trailing && <span>{trailing}</span>}
    </label>
  )
}

export function SegmentedControl({
  value,
  items,
  onValueChange,
  label,
}: {
  value: string
  items: readonly { value: string; label: string }[]
  onValueChange: (value: string) => void
  label: string
}) {
  return (
    <div className="segmented" role="tablist" aria-label={label}>
      {items.map(item => (
        <button
          type="button"
          role="tab"
          aria-selected={value === item.value}
          key={item.value}
          onClick={() => onValueChange(item.value)}
        >
          {item.label}
        </button>
      ))}
    </div>
  )
}

export function ScrollArea({
  className = '',
  ...props
}: HTMLAttributes<HTMLDivElement>) {
  return <div className={`scroll-area ${className}`.trim()} {...props} />
}

export function Empty({
  icon,
  title,
  children,
}: {
  icon: ReactNode
  title: string
  children?: ReactNode
}) {
  return (
    <div className="empty-block">
      <span aria-hidden="true">{icon}</span>
      <strong>{title}</strong>
      {children && <p>{children}</p>}
    </div>
  )
}
