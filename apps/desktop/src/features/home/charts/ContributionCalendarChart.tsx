import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { init, Rect, type ElementEvent } from "zrender";
import type { Locale } from "../../../i18n/runtime";
import { useI18n } from "../../../i18n/store";
import { Tooltip, type TooltipAnchor } from "../../../shared/ui/Tooltip";
import { ActivityUnitToggle } from "../ActivityUnitToggle";
import styles from "./ContributionCalendarChart.module.scss";
import { heatStops, neutral } from "./palette";

export type ActivityUnit = "day" | "hour";

export type ActivityPoint = {
  key: string;
  tokens: number;
};

type ContributionCalendarChartProps = {
  unit: ActivityUnit;
  onUnitChange: (unit: ActivityUnit) => void;
  data: ActivityPoint[];
  loading?: boolean;
};

type CalendarCell = ActivityPoint & {
  column: number;
  row: number;
  intensity: number;
};

type CellExtra = CalendarCell & {
  kind: "calendar-cell";
  x: number;
  y: number;
  width: number;
  height: number;
};

type ActiveCellTooltip = {
  cell: CellExtra;
  anchor: TooltipAnchor;
  pinned: boolean;
};

type AxisLabel = {
  key: string;
  text: string;
  left: number;
};

type CalendarLayout = {
  cells: CalendarCell[];
  columnCount: number;
  ticks: Array<{ key: string; text: string; column: number }>;
};

function parseHex(hex: string) {
  return [1, 3, 5].map((offset) => parseInt(hex.slice(offset, offset + 2), 16));
}

function heatColor(intensity: number) {
  const position = Math.min(intensity, 1) * heatStops.length - 1;
  const index = Math.max(0, Math.min(heatStops.length - 1, Math.floor(position)));
  const ratio = Math.max(0, position - index);
  const from = parseHex(heatStops[index]);
  const to = parseHex(heatStops[index + 1] ?? heatStops[index]);
  const mix = (channel: number) => Math.round(from[channel] + (to[channel] - from[channel]) * ratio);
  return `rgb(${mix(0)}, ${mix(1)}, ${mix(2)})`;
}

function cellColor(intensity: number) {
  return intensity === 0 ? neutral.empty : heatColor(intensity);
}

const DAY_IN_MS = 24 * 60 * 60 * 1000;
const HOUR_COLUMNS_PER_DAY = 3;
const HOURS_PER_COLUMN = 24 / HOUR_COLUMNS_PER_DAY;
const UNIT_CONFIG = {
  day: { cellAspectRatio: 0.9, cellGap: 3, rowCount: 7, axisLabelGap: 8, axisLabelWidth: 28 },
  hour: { cellAspectRatio: 1, cellGap: 2, rowCount: HOURS_PER_COLUMN, axisLabelGap: 8, axisLabelWidth: 48 },
} as const;
const resizeTransitionMs = 180;

function parseDate(date: string) {
  return new Date(`${date}T00:00:00Z`);
}

function mondayIndex(date: Date) {
  return (date.getUTCDay() + 6) % 7;
}

function cellOffset(index: number, cellSize: number, gap: number) {
  return index * (cellSize + gap);
}

function isCellExtra(value: unknown): value is CellExtra {
  return typeof value === "object" && value !== null && (value as CellExtra).kind === "calendar-cell";
}

function buildCalendarLayout(data: ActivityPoint[], locale: Locale): CalendarLayout | null {
  if (data.length === 0) return null;

  const monthFormatter = new Intl.DateTimeFormat(locale, { month: "short", timeZone: "UTC" });
  const maximum = Math.max(1, ...data.map(({ tokens }) => tokens));
  const firstDate = parseDate(data[0].key);
  const calendarStart = new Date(firstDate.getTime() - mondayIndex(firstDate) * DAY_IN_MS);
  const cells: CalendarCell[] = data.map((day) => {
    const date = parseDate(day.key);
    const daysFromStart = Math.round((date.getTime() - calendarStart.getTime()) / DAY_IN_MS);
    const intensity = day.tokens / maximum;
    return { ...day, column: Math.floor(daysFromStart / 7), row: mondayIndex(date), intensity };
  });
  const columnCount = cells.at(-1)!.column + 1;
  const ticks = cells.reduce<Array<{ key: string; text: string; column: number }>>((acc, cell) => {
    const date = parseDate(cell.key);
    const key = `${date.getUTCFullYear()}-${date.getUTCMonth()}`;
    if (acc.at(-1)?.key !== key) acc.push({ key, text: monthFormatter.format(date), column: cell.column });
    return acc;
  }, []);
  return { cells, columnCount, ticks };
}

function buildHourlyLayout(data: ActivityPoint[], locale: Locale): CalendarLayout | null {
  if (data.length === 0) return null;

  const dayFormatter = new Intl.DateTimeFormat(locale, { month: "short", day: "numeric", timeZone: "UTC" });
  const maximum = Math.max(1, ...data.map(({ tokens }) => tokens));
  const cells: CalendarCell[] = data.map((point, index) => {
    const intensity = point.tokens / maximum;
    return {
      ...point,
      column: Math.floor(index / 24) * HOUR_COLUMNS_PER_DAY + Math.floor(index % 24 / HOURS_PER_COLUMN),
      row: index % HOURS_PER_COLUMN,
      intensity,
    };
  });
  const columnCount = Math.max(1, Math.ceil(data.length / 24) * HOUR_COLUMNS_PER_DAY);
  const ticks = cells.reduce<Array<{ key: string; text: string; column: number }>>((acc, cell) => {
    if (cell.column % HOUR_COLUMNS_PER_DAY !== 0 || cell.row !== 0) return acc;
    const key = cell.key.slice(0, 10);
    if (acc.at(-1)?.key === key) return acc;
    acc.push({ key, text: dayFormatter.format(parseDate(key)), column: cell.column });
    return acc;
  }, []);
  return { cells, columnCount, ticks };
}

export function ContributionCalendarChart({ unit, onUnitChange, data, loading = false }: ContributionCalendarChartProps) {
  const { locale } = useI18n();
  const config = UNIT_CONFIG[unit];
  const scrollerRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLDivElement>(null);
  const layoutRef = useRef<CalendarLayout | null>(null);
  const scheduleDrawRef = useRef<() => void>(() => undefined);
  const tooltipRef = useRef<ActiveCellTooltip | null>(null);
  const hoveredCellRef = useRef<CellExtra | null>(null);
  const hideTimerRef = useRef<number | null>(null);
  const [tooltip, setTooltip] = useState<ActiveCellTooltip | null>(null);
  const [axisLabels, setAxisLabels] = useState<AxisLabel[]>([]);
  const layout = useMemo(
    () => (unit === "hour" ? buildHourlyLayout(data, locale) : buildCalendarLayout(data, locale)),
    [unit, data, locale],
  );
  const tokenFormatter = useMemo(() => new Intl.NumberFormat(locale), [locale]);
  layoutRef.current = layout;
  tooltipRef.current = tooltip;

  const clearTooltipHide = useCallback(() => {
    if (hideTimerRef.current !== null) {
      window.clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
  }, []);
  const closeTooltip = useCallback(() => {
    clearTooltipHide();
    hoveredCellRef.current = null;
    tooltipRef.current = null;
    setTooltip(null);
  }, [clearTooltipHide]);
  const showCellTooltip = useCallback((cell: CellExtra, pinned = false) => {
    const node = canvasRef.current;
    if (!node) return;
    clearTooltipHide();
    const current = tooltipRef.current;
    const anchor = current?.cell.key === cell.key ? current.anchor : {
      contextElement: node,
      getBoundingClientRect: () => {
        const bounds = node.getBoundingClientRect();
        return new DOMRect(bounds.left + cell.x, bounds.top + cell.y, cell.width, cell.height);
      },
    };
    const next = { cell, anchor, pinned: pinned || (current?.cell.key === cell.key && current.pinned) };
    tooltipRef.current = next;
    setTooltip(next);
  }, [clearTooltipHide]);
  const scheduleTooltipHide = useCallback((key?: string) => {
    const current = tooltipRef.current;
    if (!current || (key !== undefined && current.cell.key !== key)) return;
    clearTooltipHide();
    hideTimerRef.current = window.setTimeout(() => {
      const active = tooltipRef.current;
      if (!active || (key !== undefined && active.cell.key !== key)) return;
      const hovered = hoveredCellRef.current;
      tooltipRef.current = null;
      hideTimerRef.current = null;
      setTooltip(null);
      if (active.pinned && hovered && hovered.key !== active.cell.key) showCellTooltip(hovered);
    }, current.pinned ? 1000 : 0);
  }, [clearTooltipHide, showCellTooltip]);

  useLayoutEffect(() => {
    const scroller = scrollerRef.current;
    const node = canvasRef.current;
    if (!scroller || !node) return;

    const chart = init(node, {
      renderer: "canvas",
      width: 1,
      height: 1,
      useDirtyRect: false,
    });

    const handleMouseOver = (event: ElementEvent) => {
      const extra = event.target?.extra;
      if (!isCellExtra(extra)) return;
      hoveredCellRef.current = extra;
      const current = tooltipRef.current;
      if (current?.pinned && current.cell.key !== extra.key) return;
      showCellTooltip(extra);
    };
    const handleMouseOut = (event: ElementEvent) => {
      const extra = event.target?.extra;
      if (!isCellExtra(extra)) return;
      if (hoveredCellRef.current?.key === extra.key) hoveredCellRef.current = null;
      scheduleTooltipHide(extra.key);
    };
    const handleClick = (event: ElementEvent) => {
      const extra = event.target?.extra;
      if (isCellExtra(extra)) showCellTooltip(extra, true);
    };

    chart.on("mouseover", handleMouseOver);
    chart.on("mouseout", handleMouseOut);
    chart.on("click", handleClick);

    const cellRects = new Map<string, Rect>();
    let drawFrame = 0;
    let lastAvailableWidth = -1;
    let lastCanvasHeight = -1;
    let lastLayout: typeof layout = null;
    const draw = () => {
      const currentLayout = layoutRef.current;
      if (!currentLayout) return;
      const availableWidth = Math.floor(scroller.getBoundingClientRect().width);
      if (availableWidth <= 0 || (availableWidth === lastAvailableWidth && currentLayout === lastLayout)) return;
      const gapsWidth = (currentLayout.columnCount - 1) * config.cellGap;
      const cellWidth = Math.max(0, (availableWidth - gapsWidth) / currentLayout.columnCount);
      const cellHeight = cellWidth / config.cellAspectRatio;
      const width = availableWidth;
      const height = config.rowCount * cellHeight
        + (config.rowCount - 1) * config.cellGap;

      let lastLabelEnd = -Infinity;
      const nextAxisLabels = currentLayout.ticks.flatMap((tick) => {
        const left = Math.min(
          cellOffset(tick.column, cellWidth, config.cellGap),
          availableWidth - config.axisLabelWidth,
        );
        if (left < lastLabelEnd + config.axisLabelGap) return [];
        lastLabelEnd = left + config.axisLabelWidth;
        return [{ ...tick, left }];
      });
      setAxisLabels(nextAxisLabels);

      if (availableWidth !== lastAvailableWidth || height !== lastCanvasHeight) {
        node.style.width = "100%";
        node.style.height = `${height}px`;
        chart.resize({ width, height });
        lastAvailableWidth = availableWidth;
        lastCanvasHeight = height;
      }
      lastLayout = currentLayout;

      const currentKeys = new Set(currentLayout.cells.map((cell) => cell.key));
      for (const [key, rect] of cellRects) {
        if (currentKeys.has(key)) continue;
        chart.remove(rect);
        cellRects.delete(key);
      }

      for (const cell of currentLayout.cells) {
        const x = cellOffset(cell.column, cellWidth, config.cellGap);
        const y = cellOffset(cell.row, cellHeight, config.cellGap);
        const shape = {
          x,
          y,
          width: cellWidth,
          height: cellHeight,
          r: Math.min(3, Math.min(cellWidth, cellHeight) / 4),
        };
        const extra = {
          ...cell,
          kind: "calendar-cell" as const,
          x,
          y,
          width: cellWidth,
          height: cellHeight,
        } satisfies CellExtra;
        const current = cellRects.get(cell.key);

        if (current) {
          current.extra = extra;
          current.stopAnimation();
          current.animateTo(
            { shape, style: { fill: cellColor(cell.intensity) } },
            { duration: resizeTransitionMs, easing: "cubicOut" },
          );
          continue;
        }

        const rect = new Rect({
          shape,
          style: {
            fill: cellColor(cell.intensity),
            stroke: neutral.border,
            lineWidth: 1,
          },
          cursor: "pointer",
          extra,
        });
        cellRects.set(cell.key, rect);
        chart.add(rect);
      }
      closeTooltip();
    };
    const scheduleDraw = () => {
      window.cancelAnimationFrame(drawFrame);
      drawFrame = window.requestAnimationFrame(draw);
    };
    scheduleDrawRef.current = scheduleDraw;
    const observer = new ResizeObserver(scheduleDraw);
    observer.observe(scroller);
    scheduleDraw();

    return () => {
      observer.disconnect();
      window.cancelAnimationFrame(drawFrame);
      scheduleDrawRef.current = () => undefined;
      chart.dispose();
      clearTooltipHide();
    };
  }, [layout !== null, config, clearTooltipHide, closeTooltip, scheduleTooltipHide, showCellTooltip]);

  useLayoutEffect(() => {
    scheduleDrawRef.current();
  }, [layout]);

  const sectionLabel = t("历史活动");
  return (
    <section className={styles.root} aria-label={sectionLabel} aria-busy={loading}>
      <div className={styles.toolbar}>
        <h2>{sectionLabel}</h2>
        <ActivityUnitToggle value={unit} onChange={onUnitChange} />
      </div>
      {data.length === 0
        ? <div className={styles.empty} role="status">{loading ? t("正在加载…") : t("暂无数据")}</div>
        : <div ref={scrollerRef} className={styles.scroller}>
          <div
            ref={canvasRef}
            className={styles.canvas}
            role="img"
            aria-label={sectionLabel}
          />
          <div className={styles.axis} aria-hidden="true">
            {axisLabels.map((label) => <span key={label.key} style={{ left: label.left }}>{label.text}</span>)}
          </div>
        </div>}
      <Tooltip
        anchor={tooltip?.anchor ?? null}
        className={tooltip?.pinned ? styles.cellTooltipPinned : styles.cellTooltip}
        onPointerEnter={clearTooltipHide}
        onPointerLeave={() => scheduleTooltipHide()}
      >
        {tooltip && <div className={styles.tooltipContent}>
          <strong>{unit === "hour" ? tooltip.cell.key.replace("T", " ") : tooltip.cell.key}</strong>
          <span>{t("Token 用量：{tokens}", { tokens: tokenFormatter.format(tooltip.cell.tokens) })}</span>
        </div>}
      </Tooltip>
    </section>
  );
}
