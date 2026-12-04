import { useEffect, useRef, useState } from "react";
import { api, type PortSettingsPatch, type ProxySettings, type ProxySettingsInput, type TabSettings } from "../../shared/api";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { AccessTokenSettingsCard } from "./AccessTokenSettingsCard";
import { AppApiSettingsCard } from "./AppApiSettingsCard";
import { Button } from "../../shared/ui/Button";
import { FormField, TextInput } from "../../shared/ui/FormControls";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { ProxySettingsCard } from "./ProxySettingsCard";
import { TabSettingsCard } from "./TabSettingsCard";
import controls from "../../shared/ui/Controls.module.scss";
import styles from "./NetworkSettings.module.scss";

export function NetworkSettings() {
  const { ports } = useAppStore();
  const servicePortFixed = ports.service_port_fixed === true;
  const runtimeServicePort = Number(window.location.port) || ports.service_port;
  const message = useMessage();
  const [portDraft, setPortDraft] = useState<Partial<Record<"proxy_port" | "service_port", string>>>({});
  const [editingPorts, setEditingPorts] = useState(false);
  const [savingPorts, setSavingPorts] = useState(false);
  const [outboundProxy, setOutboundProxy] = useState<ProxySettings | null>(null);
  const [proxyError, setProxyError] = useState<string>();
  const [proxyDraft, setProxyDraft] = useState<ProxySettingsInput>({ mode: "default", address: "", auth_enabled: false, username: "", password: "" });
  const [editingProxy, setEditingProxy] = useState(false);
  const [savingProxy, setSavingProxy] = useState(false);
  const [tabSettings, setTabSettings] = useState<TabSettings | null>(null);
  const [tabError, setTabError] = useState<string>();
  const [tabDraft, setTabDraft] = useState<TabSettings>({ mode: "direct", address: "" });
  const [editingTab, setEditingTab] = useState(false);
  const [savingTab, setSavingTab] = useState(false);
  const proxyDraftDirty = useRef(false);
  const tabDraftDirty = useRef(false);

  useEffect(() => {
    let active = true;
    void api.proxySettings()
      .then((value) => {
        if (!active) return;
        setOutboundProxy(value);
        if (!proxyDraftDirty.current) {
          setProxyDraft({ mode: value.mode, address: value.address, auth_enabled: value.auth_enabled, username: value.username, password: "" });
        }
      })
      .catch((cause) => {
        if (active) setProxyError(errorText(cause));
      });
    void api.tabSettings()
      .then((value) => {
        if (!active) return;
        setTabSettings(value);
        if (!tabDraftDirty.current) setTabDraft(value);
      })
      .catch((cause) => {
        if (active) setTabError(errorText(cause));
      });
    return () => { active = false; };
  }, []);

  const parsePort = (value: string, label: string) => {
    const port = Number(value);
    if (!value.trim() || !Number.isInteger(port) || port < 0 || port > 65_535) {
      throw new Error(`${label}${t("必须是 0–65535 之间的整数")}`);
    }
    return port;
  };

  const savePorts = async () => {
    if (Object.keys(portDraft).length === 0) return;
    try {
      const next: PortSettingsPatch = {};
      if (portDraft.proxy_port !== undefined) next.proxy_port = parsePort(portDraft.proxy_port, t("代理端口"));
      if (portDraft.service_port !== undefined && !servicePortFixed) {
        const servicePort = parsePort(portDraft.service_port, t("服务端口"));
        if (servicePort === 0) throw new Error(t("服务端口必须是 1–65535 之间的整数"));
        next.service_port = servicePort;
      }
      if (Object.keys(next).length === 0) {
        setPortDraft({});
        setEditingPorts(false);
        return;
      }
      setSavingPorts(true);
      if (await appStore.updatePorts(next)) {
        setPortDraft({});
        setEditingPorts(false);
        message(t("端口设置已保存，重启软件后生效"), { duration: 4_000 });
      }
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSavingPorts(false);
    }
  };

  const editPorts = () => {
    setPortDraft({});
    setEditingPorts(true);
  };

  const cancelPortEdit = () => {
    setPortDraft({});
    setEditingPorts(false);
  };

  const editProxy = () => {
    proxyDraftDirty.current = false;
    if (outboundProxy) setProxyDraft({ mode: outboundProxy.mode, address: outboundProxy.address, auth_enabled: outboundProxy.auth_enabled, username: outboundProxy.username, password: "" });
    setEditingProxy(true);
  };

  const cancelProxyEdit = () => {
    proxyDraftDirty.current = false;
    if (outboundProxy) {
      setProxyDraft({ mode: outboundProxy.mode, address: outboundProxy.address, auth_enabled: outboundProxy.auth_enabled, username: outboundProxy.username, password: "" });
    }
    setEditingProxy(false);
  };

  const saveProxy = async () => {
    try {
      setSavingProxy(true);
      const saved = proxyError
        ? await api.replaceProxySettings({ ...proxyDraft, password: proxyDraft.password ?? "" })
        : await api.setProxySettings({ ...proxyDraft, password: proxyDraft.password || undefined });
      setProxyError(undefined);
      setOutboundProxy(saved);
      proxyDraftDirty.current = false;
      setProxyDraft({ mode: saved.mode, address: saved.address, auth_enabled: saved.auth_enabled, username: saved.username, password: "" });
      setEditingProxy(false);
      message(t("代理设置已保存"));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSavingProxy(false);
    }
  };

  const resetProxy = async () => {
    setSavingProxy(true);
    try {
      const saved = await api.replaceProxySettings({ mode: "default", address: "", auth_enabled: false, username: "", password: "" });
      setOutboundProxy(saved);
      proxyDraftDirty.current = false;
      setEditingProxy(false);
      setProxyError(undefined);
      message(t("代理设置已保存"));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSavingProxy(false);
    }
  };

  const editTab = () => {
    if (!tabSettings) return;
    tabDraftDirty.current = false;
    setTabDraft(tabSettings);
    setEditingTab(true);
  };

  const cancelTabEdit = () => {
    tabDraftDirty.current = false;
    if (tabSettings) setTabDraft(tabSettings);
    setEditingTab(false);
  };

  const saveTab = async () => {
    try {
      if (tabDraft.mode === "custom" && !tabDraft.address.trim()) throw new Error(t("TAB 服务地址不能为空"));
      setSavingTab(true);
      const saved = await api.setTabSettings({ ...tabDraft, address: tabDraft.address.trim() });
      setTabSettings(saved);
      tabDraftDirty.current = false;
      setTabDraft(saved);
      setEditingTab(false);
      message(t("TAB 设置已保存"));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSavingTab(false);
    }
  };

  return <>
    <TitledCard title={t("端口设置")} action={editingPorts ? (
      <div className={controls.actionGroup}>
        <Button size="small" disabled={savingPorts} onClick={cancelPortEdit}>{t("取消")}</Button>
        <Button variant="primary" size="small" disabled={savingPorts || Object.keys(portDraft).length === 0} onClick={() => void savePorts()}>{savingPorts ? t("保存中…") : t("保存")}</Button>
      </div>
    ) : (
      <button type="button" className={controls.textButton} onClick={editPorts}>{t("编辑")}</button>
    )}>
      <div className={styles.portSettings}>
        <div className={styles.portFields}>
          {editingPorts ? <>
            <FormField
              label={t("代理端口")}
              hint={t("Cursor 使用的本地代理端口；0 表示随机；端口被占用时启动失败。")}
            >
              <TextInput
                type="number"
                min={0}
                max={65535}
                step={1}
                value={portDraft.proxy_port ?? String(ports.proxy_port)}
                disabled={savingPorts}
                onChange={(event) => setPortDraft((draft) => ({ ...draft, proxy_port: event.target.value }))}
              />
            </FormField>
            <FormField
              label={t("服务端口")}
              hint={servicePortFixed
                ? t("由 CURSOR_LISTEN_ADDR 固定。")
                : t("端口被占用时启动失败。")}
            >
              <TextInput
                type="number"
                min={1}
                max={65535}
                step={1}
                value={portDraft.service_port ?? String(ports.service_port)}
                disabled={savingPorts || servicePortFixed}
                onChange={(event) => setPortDraft((draft) => ({ ...draft, service_port: event.target.value }))}
              />
            </FormField>
          </> : <>
            <div className={styles.portValue}><strong>{t("代理端口")}</strong><span>{ports.proxy_port}</span></div>
            <div className={styles.portValue}><strong>{t("服务端口")}</strong><span>{ports.service_port || runtimeServicePort}</span></div>
          </>}
        </div>
      </div>
    </TitledCard>
    <AccessTokenSettingsCard />
    <AppApiSettingsCard servicePort={runtimeServicePort} />
    <ProxySettingsCard
      error={proxyError}
      onReset={() => void resetProxy()}
      settings={outboundProxy}
      draft={proxyDraft}
      editing={editingProxy}
      saving={savingProxy}
      onDraftChange={(draft) => {
        proxyDraftDirty.current = true;
        setProxyDraft(draft);
      }}
      onEdit={editProxy}
      onCancel={cancelProxyEdit}
      onSave={() => void saveProxy()}
    />
    {tabError && <p className={styles.loadError} role="alert">{tabError}</p>}
    <TabSettingsCard
      settings={tabSettings}
      draft={tabDraft}
      editing={editingTab}
      saving={savingTab}
      onDraftChange={(draft) => {
        tabDraftDirty.current = true;
        setTabDraft(draft);
      }}
      onEdit={editTab}
      onCancel={cancelTabEdit}
      onSave={() => void saveTab()}
    />
  </>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}