import { useState } from "react";
import type { IconifyIcon } from "@iconify/react/offline";
import KeepAliveRouteOutlet from "keepalive-for-react-router";
import { NavLink, useLocation } from "react-router-dom";
import cursorIconUrl from "../shared/assets/icons/cursor.svg";
import { PageLayout } from "./layout/PageLayout";
import { Card } from "../shared/ui/Card";
import controls from "../shared/ui/Controls.module.scss";
import { Icon } from "../shared/ui/Icon";
import { TooltipTrigger } from "../shared/ui/TooltipTrigger";
import { flatColorAreaChartIcon, flatColorCrystalOscillatorIcon, flatColorSalesPerformanceIcon, flatColorSettingsIcon, refreshIcon } from "../shared/ui/icons";
import { appStore, useAppStore } from "../shared/store/appStore";
import styles from "./AppLayout.module.scss";
import { PageActionsTarget } from "./PageActions";

type MenuItem = { path: string; label: string; icon: IconifyIcon | string };

const keptAlivePages = ["/", "/calls", "/settings", "/harness/cursor", "/plugins"];

export function AppLayout() {
  const { busy, cursorHarness } = useAppStore();
  const location = useLocation();
  const [leftActionTarget, setLeftActionTarget] = useState<HTMLDivElement | null>(null);
  const [rightActionTarget, setRightActionTarget] = useState<HTMLDivElement | null>(null);
  const menuItems: MenuItem[] = [
    { path: "/", label: t("概览"), icon: flatColorAreaChartIcon },
    { path: "/calls", label: t("调用"), icon: flatColorSalesPerformanceIcon },
    { path: "/harness/cursor", label: "Cursor", icon: cursorIconUrl },
    { path: "/plugins", label: t("插件"), icon: flatColorCrystalOscillatorIcon },
    { path: "/settings", label: t("设置"), icon: flatColorSettingsIcon },
  ];

  return <PageLayout className={styles.root}>
    <Card as="aside" className={styles.menuCard}>
      <nav className={styles.navigation} aria-label={t("主菜单")}>
        {menuItems.map((item) => <div className={styles.navigationRow} key={item.path}>
          <NavLink to={item.path} end={item.path === "/"}>
            {typeof item.icon === "string"
              ? <Icon src={item.icon} size="1.3em" />
              : <Icon icon={item.icon} size="1.3em" />}
            <span>{item.label}</span>
            {item.path === "/harness/cursor" && cursorHarness && <span
              className={styles.menuStatusTag}
              data-taken={cursorHarness.settings_applied || undefined}
              data-error={cursorHarness.integration === "degraded" || undefined}
            >
              {cursorHarness.integration === "degraded" ? t("异常") : cursorHarness.settings_applied ? t("已接管") : t("未接管")}
            </span>}
          </NavLink>
        </div>)}
      </nav>
    </Card>
    <main className={styles.content}>
      {location.pathname !== "/calls" && location.pathname !== "/settings" && <div className={styles.actionRegion}>
        <Card className={[styles.actions, location.pathname === "/" && styles.filterActions].filter(Boolean).join(" ")}>
          <div ref={setLeftActionTarget} className={styles.pageActions} />
          {location.pathname !== "/" && <TooltipTrigger label={t("刷新")}><button className={controls.iconButton} aria-label={t("刷新")} disabled={busy} onClick={() => void appStore.refresh()}>
            <Icon className={busy ? controls.spin : ""} icon={refreshIcon} size="1.1em" />
          </button></TooltipTrigger>}
          <div ref={setRightActionTarget} className={styles.pageActions} />
        </Card>
      </div>}
      <PageActionsTarget.Provider value={{ left: leftActionTarget, right: rightActionTarget }}>
        <KeepAliveRouteOutlet
          activeCacheKey={location.pathname}
          include={keptAlivePages}
          max={keptAlivePages.length}
          enableActivity
          containerClassName={styles.keepAliveContainer}
          cacheNodeClassName={styles.keepAlivePage}
        />
      </PageActionsTarget.Provider>
    </main>
  </PageLayout>;
}
