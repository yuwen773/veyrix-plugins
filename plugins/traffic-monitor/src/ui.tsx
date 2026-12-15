import type { ReactNode } from 'react'
export {
  Button,
  Glass as Surface,
  Input,
  ScrollArea,
  SegmentedControl,
} from 'glisse'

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
