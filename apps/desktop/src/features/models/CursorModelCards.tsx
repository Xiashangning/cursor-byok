import type { IconifyIcon } from "@iconify/react/offline";
import { useEffect, useRef, type KeyboardEvent, type ReactNode } from "react";
import Sortable from "sortablejs";
import type { Model, PluginModelDescriptor } from "../../shared/api";
import { StateBadge } from "../../shared/ui/Badge";
import { Card } from "../../shared/ui/Card";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { claudeIcon, dragIcon, editIcon, flatColorOrganizationIcon, openAiIcon } from "../../shared/ui/icons";
import { TruncatedButton } from "../../shared/ui/TruncatedButton";
import { CursorModelTestResult, type CursorModelTestState } from "./CursorModelTestResult";
import { moveModelHash } from "./modelOrder";
import styles from "./CursorSettings.module.scss";

export type CursorModelGroup = {
  key: string;
  label: string;
  icon: IconifyIcon;
  models: Model[];
};

type CursorModelCardsProps = {
  models: Model[];
  pluginModels: PluginModelDescriptor[];
  disabled: boolean;
  testingModelHashes: Set<string>;
  testResults: Map<string, CursorModelTestState>;
  onTest: (model: Model) => void;
  onEdit: (model: Model) => void;
  onDuplicate: (model: Model) => void;
  onDelete: (model: Model) => void;
  onTestPluginModel: (model: PluginModelDescriptor) => void;
  onEditPluginModel: (model: PluginModelDescriptor) => void;
  onReorder: (modelHashes: string[]) => void;
  onGroupSettings: (group: CursorModelGroup) => void;
};

type ModelGridProps = {
  models: Model[];
  disabled: boolean;
  testingModelHashes: Set<string>;
  testResults: Map<string, CursorModelTestState>;
  onTest: (model: Model) => void;
  onEdit: (model: Model) => void;
  onDuplicate: (model: Model) => void;
  onDelete: (model: Model) => void;
  onReorder: (modelHashes: string[]) => void;
};

/// Built-in models are always grouped by provider (request host); the group
/// label is the user-editable `group_name` or the host fallback.
export function cursorModelGroups(models: Model[]): CursorModelGroup[] {
  const groups = new Map<string, CursorModelGroup>();
  for (const model of models) {
    const key = providerDomain(model.base_url);
    const group = groups.get(key);
    if (group) {
      group.models.push(model);
    } else {
      groups.set(key, {
        key,
        label: model.group_name?.trim() || key,
        icon: flatColorOrganizationIcon,
        models: [model],
      });
    }
  }
  return [...groups.values()];
}

export function CursorModelCards(props: CursorModelCardsProps) {
  const groups = cursorModelGroups(props.models);
  const orderedHashes = props.models.map((model) => model.model_hash);
  // Sort order is global, but the visible layout is provider-grouped. Moving a
  // card only permutes the global positions occupied by that provider.
  const reorderGroup = (group: CursorModelGroup) => (hashes: string[]) => {
    const groupHashes = new Set(group.models.map((model) => model.model_hash));
    const positions = orderedHashes
      .map((hash, index) => groupHashes.has(hash) ? index : -1)
      .filter((index) => index >= 0);
    const next = orderedHashes.slice();
    positions.forEach((position, index) => {
      next[position] = hashes[index];
    });
    props.onReorder(next);
  };

  return <div className={styles.modelGroups}>
    {groups.map((group) => <ModelGroup
      key={group.key}
      label={group.label}
      icon={group.icon}
      count={group.models.length}
      onSettings={() => props.onGroupSettings(group)}
    >
      <ModelGrid
        models={group.models}
        disabled={props.disabled}
        testingModelHashes={props.testingModelHashes}
        testResults={props.testResults}
        onTest={props.onTest}
        onEdit={props.onEdit}
        onDuplicate={props.onDuplicate}
        onDelete={props.onDelete}
        onReorder={reorderGroup(group)}
      />
    </ModelGroup>)}
    {pluginGroups(props.pluginModels).map((group) => <ModelGroup
      key={`plugin:${group.pluginId}`}
      label={group.pluginName}
      iconSrc={group.icon}
      count={group.models.length}
    >
      <div className={styles.modelGrid}>
        {group.models.map((model) => <PluginModelCard
          key={model.id}
          model={model}
          disabled={props.disabled}
          testing={props.testingModelHashes.has(model.id)}
          result={props.testResults.get(model.id)}
          onTest={() => props.onTestPluginModel(model)}
          onEdit={() => props.onEditPluginModel(model)}
        />)}
      </div>
    </ModelGroup>)}
  </div>;
}

function pluginGroups(models: PluginModelDescriptor[]) {
  const groups: { pluginId: string; pluginName: string; icon: string; models: PluginModelDescriptor[] }[] = [];
  for (const model of models) {
    let group = groups.find((candidate) => candidate.pluginId === model.pluginId);
    if (!group) {
      group = { pluginId: model.pluginId, pluginName: model.pluginName, icon: model.icon, models: [] };
      groups.push(group);
    }
    group.models.push(model);
  }
  return groups;
}

function ModelGroup({ label, icon, iconSrc, count, onSettings, children }: {
  label: string;
  icon?: IconifyIcon;
  iconSrc?: string;
  count: number;
  onSettings?: () => void;
  children: ReactNode;
}) {
  return <section className={styles.modelGroup}>
    <div className={styles.groupHeader}>
      <span className={styles.groupIcon} aria-hidden="true">
        {icon && <Icon icon={icon} size="1.1em" />}
        {iconSrc && <Icon src={iconSrc} size="1.1em" />}
      </span>
      <h2 className={styles.groupLabel}>{label}</h2>
      <span className={styles.groupCount}>{t("{count} 个模型", { count })}</span>
      {onSettings && <button type="button" className={styles.groupSettings} onClick={onSettings}>
        <Icon icon={editIcon} size="1em" />
        {t("编辑供应商")}
      </button>}
    </div>
    {children}
  </section>;
}

function ModelGrid({
  models,
  disabled,
  testingModelHashes,
  testResults,
  onTest,
  onEdit,
  onDuplicate,
  onDelete,
  onReorder,
}: ModelGridProps) {
  const grid = useRef<HTMLDivElement>(null);
  const sortable = useRef<Sortable | null>(null);
  const currentModels = useRef(models);
  const reorder = useRef(onReorder);
  currentModels.current = models;
  reorder.current = onReorder;

  useEffect(() => {
    if (!grid.current) return;
    sortable.current = Sortable.create(grid.current, {
      animation: 160,
      dataIdAttr: "data-model-hash",
      draggable: `.${styles.modelCard}`,
      handle: `.${styles.sortHandle}`,
      ghostClass: styles.sortGhost,
      chosenClass: styles.sortChosen,
      dragClass: styles.sortDragging,
      forceFallback: true,
      fallbackOnBody: true,
      fallbackTolerance: 3,
      onEnd: (event) => {
        const oldIndex = event.oldDraggableIndex ?? event.oldIndex;
        const newIndex = event.newDraggableIndex ?? event.newIndex;
        if (typeof oldIndex !== "number"
          || typeof newIndex !== "number"
          || oldIndex === newIndex) {
          sortable.current?.sort(currentModels.current.map((model) => model.model_hash), false);
          return;
        }
        const reordered = currentModels.current.slice();
        const [moved] = reordered.splice(oldIndex, 1);
        if (!moved || newIndex < 0 || newIndex > reordered.length) {
          sortable.current?.sort(currentModels.current.map((model) => model.model_hash), false);
          return;
        }
        reordered.splice(newIndex, 0, moved);
        reorder.current(reordered.map((model) => model.model_hash));
      },
    });
    return () => {
      sortable.current?.destroy();
      sortable.current = null;
    };
  }, []);

  useEffect(() => {
    sortable.current?.option("disabled", disabled);
    sortable.current?.sort(models.map((model) => model.model_hash), false);
  }, [disabled, models]);

  const reorderFromKeyboard = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    const destinations: Partial<Record<string, number>> = {
      ArrowUp: index - 1,
      ArrowLeft: index - 1,
      ArrowDown: index + 1,
      ArrowRight: index + 1,
      Home: 0,
      End: models.length - 1,
    };
    const destination = destinations[event.key];
    if (destination === undefined) return;
    event.preventDefault();
    const clamped = Math.max(0, Math.min(destination, models.length - 1));
    if (disabled || clamped === index) return;
    onReorder(moveModelHash(models.map((model) => model.model_hash), index, clamped));
  };

  return <div ref={grid} className={styles.modelGrid}>
    {models.map((model, index) => {
      const result = testResults.get(model.model_hash);
      const testing = testingModelHashes.has(model.model_hash);
      const configured = Boolean(model.model_id.trim() && model.base_url.trim() && model.api_key.trim());
      return <Card
        as="article"
        aria-label={model.display_name}
        className={styles.modelCard}
        data-model-hash={model.model_hash}
        aria-busy={testing}
        key={model.model_hash}
      >
        <button
          type="button"
          className={`${controls.iconButton} ${styles.sortHandle}`}
          disabled={disabled}
          aria-label={t("拖动排序")}
          aria-keyshortcuts="ArrowUp ArrowDown ArrowLeft ArrowRight Home End"
          title={t("拖动排序")}
          onClick={(event) => event.stopPropagation()}
          onKeyDown={(event) => reorderFromKeyboard(event, index)}
        >
          <Icon icon={dragIcon} size="1.25em" />
        </button>
        <div className={styles.modelCardContent}>
          <div className={styles.modelCardTop}>
            <div className={styles.modelCardName}>
              <span className={styles.modelCardNameText} title={model.display_name}>{model.display_name}</span>
              <span className={styles.modelCardModelId} title={model.model_id}>{model.model_id}</span>
            </div>
            <div className={styles.modelBadges}>
              <StateBadge tone={configured ? "success" : "neutral"}>
                {configured ? t("已配置") : t("未配置")}
              </StateBadge>
              <span className={styles.modelTypeBadge}>
                <Icon icon={model.type === "anthropic" ? claudeIcon : openAiIcon} />
                {model.type === "anthropic" ? "Anthropic" : "OpenAI"}
              </span>
            </div>
          </div>
          <div className={styles.modelCardTest} aria-live="polite">
            {(result || testing) && <CursorModelTestResult state={result} testing={testing} />}
          </div>
          <div className={styles.modelCardActions}>
            <TruncatedButton className={styles.testAction} size="small" disabled={(disabled || !model.model_id.trim()) && !testing} label={testing ? t("取消测试") : t("测试")} onClick={() => onTest(model)} />
            <TruncatedButton size="small" disabled={disabled} label={t("编辑")} onClick={() => onEdit(model)} />
            <TruncatedButton size="small" disabled={disabled} label={t("复制")} onClick={() => onDuplicate(model)} />
            <TruncatedButton size="small" className={controls.danger} disabled={disabled} label={t("删除")} onClick={() => onDelete(model)} />
          </div>
        </div>
      </Card>;
    })}
  </div>;
}

function PluginModelCard({ model, disabled, testing, result, onTest, onEdit }: {
  model: PluginModelDescriptor;
  disabled: boolean;
  testing: boolean;
  result: CursorModelTestState | undefined;
  onTest: () => void;
  onEdit: () => void;
}) {
  return <Card as="article" aria-label={model.displayName} aria-busy={testing} className={styles.modelCard}>
    <div className={styles.modelCardContent}>
      <div className={styles.modelCardTop}>
        <div className={styles.modelCardName}>
          <span className={styles.modelCardNameText} title={model.displayName}>{model.displayName}</span>
          <span className={styles.modelCardModelId} title={model.modelId}>{model.modelId}</span>
        </div>
        <StateBadge tone="success">{t("已配置")}</StateBadge>
      </div>
      <div className={styles.modelCardTest} aria-live="polite">
        {(result || testing) && <CursorModelTestResult state={result} testing={testing} />}
      </div>
      <div className={styles.modelCardActions}>
        <TruncatedButton className={styles.testAction} size="small" disabled={disabled && !testing} label={testing ? t("取消测试") : t("测试")} onClick={onTest} />
        <TruncatedButton size="small" disabled={disabled} label={t("编辑")} onClick={onEdit} />
      </div>
    </div>
  </Card>;
}

function providerDomain(baseUrl: string) {
  const value = baseUrl.trim();
  try {
    return new URL(value).hostname.toLowerCase() || value;
  } catch {
    try {
      return new URL(`https://${value}`).hostname.toLowerCase() || value;
    } catch {
      return value;
    }
  }
}
