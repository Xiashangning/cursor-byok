import { useEffect, useRef } from "react";
import { HashRouter, Navigate, Route, Routes } from "react-router-dom";
import { TooltipProvider } from "./shared/ui/Tooltip";
import { MessageProvider } from "./shared/ui/MessageProvider";
import { useMessage } from "./shared/ui/message";
import { AppFrame } from "./shell/AppFrame";
import { AppLayout } from "./shell/AppLayout";
import { AccessTokenGate } from "./shell/AccessTokenGate";
import { CallsPage } from "./features/calls/CallsPage";
import { CallDetailsPage } from "./features/calls/CallDetailsPage";
import { CursorSettingsPage } from "./features/models/CursorSettingsPage";
import { HomePage } from "./features/home/HomePage";
import { PluginManagementPage } from "./features/plugins/PluginManagementPage";
import { SettingsPage } from "./features/settings/SettingsPage";
import { formatBytes } from "./features/settings/formatBytes";
import { api } from "./shared/api";
import { hasNativeAppLifecycle } from "./shared/native/appLifecycle";
import { appStore, useAppStore } from "./shared/store/appStore";

export function App() {
  return (
    <TooltipProvider>
      <HashRouter>
        <Routes>
          <Route path="calls/:callId" element={<CallDetailsPage />} />
          <Route element={<AppFrame />}>
            <Route element={<AppLayout />}>
              <Route index element={<HomePage />} />
              <Route path="calls" element={<CallsPage />} />
              <Route path="harness/cursor" element={<CursorSettingsPage />} />
              <Route path="plugins" element={<PluginManagementPage />} />
              <Route path="settings" element={<SettingsPage />} />
            </Route>
            <Route path="*" element={<Navigate to="/" replace />} />
          </Route>
        </Routes>
      </HashRouter>
      <AccessTokenGate />
      <StorageResetNotice />
      <AppMessages />
    </TooltipProvider>
  );
}

export function StorageResetNotice() {
  const showMessage = useMessage();

  useEffect(() => {
    if (!hasNativeAppLifecycle()) return;
    let active = true;
    void api.takeStorageResetResult()
      .then(async (result) => {
        if (!active || !result) return;
        showMessage(result.status === "succeeded"
          ? t("完整清空完成，释放 {size}", { size: formatBytes(result.freed_bytes) })
          : result.message || t("完整清空失败"));
        await appStore.refresh();
      })
      .catch((cause) => {
        if (active) showMessage(cause instanceof Error ? cause.message : String(cause));
      });
    return () => { active = false; };
  }, [showMessage]);

  return null;
}

function AppMessages() {
  const { error } = useAppStore();
  const previousError = useRef<string | null>(null);
  const showMessage = useMessage();

  useEffect(() => {
    if (error && error !== previousError.current) showMessage(error);
    previousError.current = error;
  }, [error, showMessage]);

  return <MessageProvider />;
}
