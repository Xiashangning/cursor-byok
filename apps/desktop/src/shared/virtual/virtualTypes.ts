import type { CSSProperties, ReactNode } from "react"

export interface VirtualListApi {
  scrollToIndex(
    index: number,
    align?: "start" | "center" | "end" | "auto"
  ): void
}

export interface VirtualListRenderContext {
  index: number
}

export interface VirtualListProps<TItem> {
  items: TItem[]
  getKey: (item: TItem, index: number) => string
  estimateSize: (item: TItem, index: number) => number
  renderItem: (item: TItem, context: VirtualListRenderContext) => ReactNode

  overscan?: number
  itemGap?: number
  scrollbarSize?: number
  scrollbarInsetTop?: CSSProperties["top"]
  className?: string
  contentClassName?: string
  style?: CSSProperties
  onReady?: (api: VirtualListApi) => void
}
