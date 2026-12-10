import { useEffect, useMemo, useState, type ReactNode } from "react";
import { ScrollableContent } from "../virtual/ScrollableContent";
import { Pagination } from "./Pagination";
import styles from "./DataTable.module.scss";

export type DataTableColumn<T> = {
  key: string;
  header: ReactNode;
  render: (row: T) => ReactNode;
  className?: string;
  sticky?: "right";
};

export function DataTable<T>({ rows, columns, rowKey, minWidth, emptyText = t("暂无数据") }: {
  rows: T[];
  columns: DataTableColumn<T>[];
  rowKey: (row: T) => string | number;
  minWidth?: number | string;
  emptyText?: ReactNode;
}) {
  const [page, setPage] = useState(1);
  const pageSize = 20;
  const pageCount = Math.max(1, Math.ceil(rows.length / pageSize));
  useEffect(() => { if (page > pageCount) setPage(pageCount); }, [page, pageCount]);
  const pageRows = useMemo(() => rows.slice((page - 1) * pageSize, page * pageSize), [page, rows]);
  return <div className={styles.root}>
    <div className={[styles.tableRegion, columns.some((column) => column.sticky === "right") && styles.hasStickyRight].filter(Boolean).join(" ")}>
      <ScrollableContent horizontal className={[styles.viewport, rows.length === 0 ? styles.emptyViewport : ""].filter(Boolean).join(" ")} contentClassName={styles.tableContent} scrollbarInsetTop="30px">
        <table className={styles.table} style={{ minWidth }}>
        <thead><tr>{columns.map((column) => <th key={column.key} className={columnClass(column)}>{column.header}</th>)}</tr></thead>
        <tbody>{pageRows.map((row) => <tr key={rowKey(row)}>{columns.map((column) => <td key={column.key} className={columnClass(column)}>{column.render(row)}</td>)}</tr>)}</tbody>
        </table>
      </ScrollableContent>
      {rows.length === 0 && <div className={styles.emptyState}>{emptyText}</div>}
    </div>
    <Pagination page={page} pageCount={pageCount} total={rows.length} onPageChange={setPage} />
  </div>;
}

function columnClass<T>(column: DataTableColumn<T>) {
  return [column.className, column.sticky === "right" ? styles.stickyRight : ""].filter(Boolean).join(" ") || undefined;
}
