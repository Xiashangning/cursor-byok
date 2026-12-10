import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Compiles the production Cursor settings cards (TAB settings, cleanup) and
// runs them with mocked presentation leaves and HTTP. The assertions cover the
// selection contract, the wire payloads, and the panel composition, not DOM
// layout or a real Cursor installation.

type Node = { type: any; props: Record<string, any> };

const compiled = new Map<string, Promise<string>>();
async function compile(relative: string): Promise<string> {
  const entry = fileURLToPath(new URL(`../src/${relative}`, import.meta.url));
  if (!compiled.has(entry)) {
    compiled.set(entry, (async () => {
      const result = await build({
        configFile: false,
        logLevel: "silent",
        build: {
          write: false,
          minify: false,
          lib: { entry, formats: ["cjs"], fileName: "cursor-settings" },
          rollupOptions: { external: (id) => id !== entry },
        },
      });
      const output = (Array.isArray(result) ? result[0] : result) as {
        output: { type: string; code?: string }[];
      };
      const code = output.output.find((item) => item.type === "chunk")?.code;
      assert.ok(code);
      return code;
    })());
  }
  return compiled.get(entry)!;
}

const translate = (source: string, params?: Record<string, unknown>) => params
  ? source.replace(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g, (_match, name) => String(params[name]))
  : source;

async function load(relative: string, mocks: Record<string, any>) {
  const module = { exports: {} as any };
  runInNewContext(await compile(relative), {
    module,
    exports: module.exports,
    t: translate,
    console,
    Error,
    Date,
    Set,
    window: { location: { protocol: "http:", hostname: "127.0.0.1", port: "" } },
    require: (id: string) => {
      if (id in mocks) return mocks[id];
      if (id === "react/jsx-runtime") {
        return {
          jsx: (type: any, props: any) => ({ type, props }),
          jsxs: (type: any, props: any) => ({ type, props }),
          Fragment: "Fragment",
        };
      }
      if (id.endsWith(".scss")) return {};
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

function find(value: any, predicate: (node: Node) => boolean): Node | undefined {
  if (!value || typeof value !== "object") return;
  if (value.type && value.props && predicate(value)) return value;
  for (const child of Object.values(value)) {
    const found = find(child, predicate);
    if (found) return found;
  }
}

function findAll(value: any, predicate: (node: Node) => boolean, out: Node[] = []): Node[] {
  if (!value || typeof value !== "object") return out;
  if (value.type && value.props && predicate(value)) out.push(value);
  for (const child of Object.values(value)) findAll(child, predicate, out);
  return out;
}

const tabMocks = {
  "../../shared/ui/Button": { Button: "Button" },
  "../../shared/ui/FormControls": { TextInput: "TextInput" },
  "../../shared/ui/Select": { Select: "Select" },
  "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
};

const tabSettings = { mode: "custom", address: "https://tab.example" };

async function renderTabCard(saving: boolean) {
  const { CursorTabSettingsCard } = await load("features/models/CursorTabSettingsCard.tsx", tabMocks);
  let saves = 0;
  const tree = CursorTabSettingsCard({
    settings: tabSettings,
    draft: tabSettings,
    editing: true,
    saving,
    onDraftChange: () => {},
    onEdit: () => {},
    onCancel: () => {},
    onSave: () => { saves += 1; },
  });
  return { tree, saves: () => saves };
}

test("TAB controls cannot submit again while saving", async () => {
  const { tree, saves } = await renderTabCard(true);
  const input = find(tree, (node) => node.type === "TextInput")!;
  assert.equal(input.props.disabled, true);
  input.props.onKeyDown({ key: "Enter" });
  assert.equal(saves(), 0);
  const select = find(tree, (node) => node.type === "Select")!;
  assert.equal(select.props.disabled, true);
  assert.deepEqual(Array.from(select.props.options, (option: any) => option.value), ["direct", "custom"]);
});

const session = (id: string, kind: string) => ({
  id,
  kind,
  title: `session ${id}`,
  preview: `first message of ${id}`,
  created_at_ms: 1_700_000_000_000,
  updated_at_ms: 1_700_000_000_000,
  message_count: kind === "empty" ? 0 : 3,
});

const plan = {
  selection: {
    ids: ["empty-1", "orphan-1"],
    include_cache: true,
    include_browser: false,
    include_history: false,
    include_ai_tracking: false,
  },
  conversation_ids: ["empty-1", "orphan-1", "child-1"],
  sessions: 2,
  conversations: 3,
  files: 4,
  bytes: 1024,
  database_rows: 5,
  orphan_database_rows: 0,
  orphan_database_bytes: 0,
  orphan_layout_rows: 0,
  orphan_layout_bytes: 0,
  recent_workspace_entries: 0,
  project_files: 0,
  project_bytes: 0,
  cache_files: 2,
  cache_bytes: 2048,
  browser_files: 0,
  browser_bytes: 0,
  history_files: 0,
  history_bytes: 0,
  ai_tracking_files: 0,
  ai_tracking_bytes: 0,
  stale_workspace_files: 0,
  stale_workspace_bytes: 0,
};

type Frame = {
  states: any[];
  memos: Array<{ deps: any[]; value: any }>;
  effects: Array<any[] | undefined>;
  pending: Array<() => void>;
};

async function fixture(options: {
  sessions?: ReturnType<typeof session>[];
  cursorRunning?: boolean;
  cacheBytes?: number;
  planFailure?: string | null;
  applyFailure?: string | null;
  scanFailure?: string | null;
} = {}) {
  const {
    sessions = [],
    cursorRunning = false,
    cacheBytes = 4096,
    planFailure = null,
    applyFailure = null,
    scanFailure = null,
  } = options;

  const requests: Array<{ url: string; body: any }> = [];
  const messages: string[] = [];
  const inflight = new Set<Promise<unknown>>();
  let scans = 0;

  const track = (call: Promise<unknown>) => {
    inflight.add(call);
    void call.catch(() => {}).finally(() => inflight.delete(call));
    return call;
  };
  const api = {
    cursorCleanupScan: () => track((async () => {
      scans += 1;
      if (scanFailure) throw new Error(scanFailure);
      return {
        cursor_running: cursorRunning,
        sessions,
        cache_bytes: cacheBytes,
        orphan_database_rows: 0,
        orphan_database_bytes: 0,
        orphan_layout_rows: 0,
        orphan_layout_bytes: 0,
        recent_workspace_entries: 0,
        browser_bytes: 0,
        history_bytes: 0,
        ai_tracking_bytes: 0,
        stale_workspace_files: 0,
        stale_workspace_bytes: 0,
      };
    })()),
    cursorCleanupPlan: (body: any) => track((async () => {
      requests.push({ url: "plan", body });
      if (planFailure) throw new Error(planFailure);
      return plan;
    })()),
    cursorCleanupApply: (body: any) => track((async () => {
      requests.push({ url: "apply", body });
      if (applyFailure) throw new Error(applyFailure);
      return plan;
    })()),
  };

  const frames = new Map<string, Frame>();
  const pendingEffects: Array<() => void> = [];
  let frame: Frame = { states: [], memos: [], effects: [], pending: [] };
  let cursor = 0;

  const hooks = {
    useState(initial: any) {
      const owner = frame;
      const index = cursor++;
      if (!(index in owner.states)) {
        owner.states[index] = typeof initial === "function" ? initial() : initial;
      }
      return [owner.states[index], (value: any) => {
        owner.states[index] = typeof value === "function" ? value(owner.states[index]) : value;
      }];
    },
    useMemo(factory: () => any, deps: any[] = []) {
      const index = cursor++;
      const cached = frame.memos[index];
      if (cached && cached.deps.length === deps.length && deps.every((value, i) => Object.is(value, cached.deps[i]))) {
        return cached.value;
      }
      const value = factory();
      frame.memos[index] = { deps, value };
      return value;
    },
    useCallback(factory: any, deps: any[] = []) {
      return hooks.useMemo(() => factory, deps);
    },
    useEffect(effect: () => void, deps: any[] = []) {
      const index = cursor++;
      const previous = frame.effects[index];
      if (previous && previous.length === deps.length && deps.every((value, i) => Object.is(value, previous[i]))) {
        return;
      }
      frame.effects[index] = deps;
      frame.pending.push(effect);
    },
  };

  const { CursorCleanupCard } = await load("features/models/CursorCleanupCard.tsx", {
    react: hooks,
    "../../shared/api": { api },
    "../../shared/ui/Button": { Button: "Button" },
    "../../shared/ui/Checkbox": { Checkbox: "Checkbox" },
    "../../shared/ui/Controls.module.scss": {},
    "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
    "../../shared/ui/message": { useMessage: () => (text: string) => messages.push(text) },
    "../settings/formatBytes": { formatBytes: (bytes: number) => `${bytes} B` },
    "./CursorCleanupPreview": await load("features/models/CursorCleanupPreview.tsx", {
      "../../shared/api": {},
      "../../shared/ui/Checkbox": { Checkbox: "Checkbox" },
    }),
    "./CursorCleanupAdvanced": { CursorCleanupAdvanced: "CursorCleanupAdvanced" },
    "./CursorCleanupConfirm": await load("features/models/CursorCleanupConfirm.tsx", {
      react: hooks,
      "../../i18n/store": { useI18n: () => ({ locale: "en-US" }) },
      "../../shared/api": {},
      "../../shared/ui/Modal": { Modal: "Modal" },
      "../../shared/ui/FormControls": { TextInput: "TextInput" },
      "../settings/formatBytes": { formatBytes: (bytes: number) => `${bytes} B` },
    }),
  });

  function call(component: any, props: any, key: string) {
    const next = frames.get(key) ?? { states: [], memos: [], effects: [], pending: [] };
    frames.set(key, next);
    const outer = frame;
    frame = next;
    cursor = 0;
    const rendered = component(props);
    frame = outer;
    pendingEffects.push(...next.pending.splice(0));
    return rendered;
  }

  function expand(value: any, path = "root"): any {
    if (Array.isArray(value)) return value.map((item, index) => expand(item, `${path}.${index}`));
    if (!value || typeof value !== "object" || !("type" in value)) return value;
    if (typeof value.type === "function") {
      const rendered = call(value.type, value.props, `${path}:${value.type.name}`);
      return { type: value.type.name, props: { ...value.props, children: expand(rendered, `${path}>${value.type.name}`) } };
    }
    const props = { ...value.props };
    if ("children" in props) props.children = expand(props.children, `${path}.children`);
    return { type: value.type, props };
  }

  let tree: Node;
  function render() {
    pendingEffects.length = 0;
    tree = expand(call(CursorCleanupCard, {}, "card"), "card");
    pendingEffects.splice(0).forEach((effect) => effect());
  }

  const drain = () => new Promise<void>((resolve) => setImmediate(resolve));
  async function flush() {
    for (let round = 0; round < 20; round += 1) {
      if (inflight.size) await Promise.allSettled([...inflight]);
      await drain();
      render();
      if (!inflight.size) return;
    }
    throw new Error("cursor cleanup requests did not settle");
  }

  render();
  await flush();

  const checkboxes = () => findAll(tree, (node) => node.type === "Checkbox");
  const listChecks = () => findAll(find(tree, (node) => node.type === "SessionList")!, (node) => node.type === "Checkbox");
  const confirm = () => find(tree, (node) => node.type === "Modal")!;
  const action = (label: string) => {
    const found = find(tree, (node) => node.type === "Button" && node.props.children === label);
    assert.ok(found, `missing action: ${label}`);
    return found;
  };

  return {
    messages,
    render,
    flush,
    scans: () => scans,
    checkboxes,
    listChecks,
    confirm,
    action,
    request(url: "plan" | "apply") {
      const bodies = requests.filter((item) => item.url === url).map((item) => item.body);
      const body = bodies.at(-1);
      return body && JSON.parse(JSON.stringify(body));
    },
    text: () => JSON.stringify(tree),
    toggleSession(index: number, checked: boolean) {
      listChecks()[index].props.onChange(checked);
      render();
    },
    toggleAll(checked: boolean) {
      checkboxes()[0].props.onChange(checked);
      render();
    },
    setOptions(patch: Record<string, boolean>) {
      const advanced = find(tree, (node) => node.type === "CursorCleanupAdvanced")!;
      advanced.props.onChange({ ...advanced.props.options, ...patch });
      render();
    },
    async previewPlan() {
      action("预览并清理").props.onClick();
      await flush();
    },
    previewTitle() {
      return find(tree, (item) => item.type === "h3")?.props.children;
    },
    pressSession(key: string) {
      const list = findAll(find(tree, (item) => item.type === "SessionList")!, (item) => item.type === "ul")[0];
      const currentTarget = { children: sessions.map(() => ({ scrollIntoView: () => {} })) };
      list.props.onKeyDown({
        key,
        preventDefault: () => {},
        currentTarget,
        target: currentTarget,
      });
      render();
    },
    typePhrase(value: string) {
      find(confirm()!.props.children, (node) => node.type === "TextInput")!.props.onChange({ target: { value } });
      render();
    },
    async submitConfirm() {
      confirm()!.props.onSubmit();
      await flush();
    },
  };
}

const MIXED = [
  session("empty-1", "empty"),
  session("orphan-1", "orphan"),
  session("archived-1", "archived"),
  session("history-1", "history"),
];

test("a fresh scan pre-selects only empty and orphaned sessions", async () => {
  const card = await fixture({ sessions: MIXED });
  assert.equal(card.scans(), 1);
  assert.deepEqual(card.listChecks().map((node) => node.props.checked), [true, true, false, false]);
});

test("the plan request carries exactly the selected ids and advanced choices", async () => {
  const card = await fixture({ sessions: MIXED });
  await card.previewPlan();
  assert.deepEqual(card.request("plan"), {
    ids: ["empty-1", "orphan-1"],
    include_cache: true,
    include_browser: false,
    include_history: false,
    include_ai_tracking: false,
  });

  card.toggleSession(2, true);
  card.toggleSession(0, false);
  card.setOptions({ cache: false, browser: true, history: true, aiTracking: true });
  await card.previewPlan();
  assert.deepEqual(card.request("plan"), {
    ids: ["orphan-1", "archived-1"],
    include_cache: false,
    include_browser: true,
    include_history: true,
    include_ai_tracking: true,
  });
});

test("select all and deselect all cover every listed session", async () => {
  const card = await fixture({ sessions: MIXED });
  card.toggleAll(true);
  assert.deepEqual(card.listChecks().map((node) => node.props.checked), [true, true, true, true]);

  card.toggleAll(false);
  assert.deepEqual(card.listChecks().map((node) => node.props.checked), [false, false, false, false]);
});

test("nothing selected with every advanced scope off blocks the plan", async () => {
  const card = await fixture({ sessions: MIXED });
  card.toggleAll(false);
  assert.equal(card.action("预览并清理").props.disabled, false);

  card.setOptions({ cache: false });
  assert.equal(card.action("预览并清理").props.disabled, true);
});

test("applying needs the DELETE phrase and rescans afterwards", async () => {
  const card = await fixture({ sessions: MIXED });
  await card.previewPlan();
  assert.equal(card.confirm().props.open, true);

  card.typePhrase("delete");
  assert.equal(card.confirm().props.submitDisabled, false, "the phrase is case insensitive");
  card.typePhrase("DELET");
  assert.equal(card.confirm().props.submitDisabled, true);
  card.typePhrase(" DELETE ");
  assert.equal(card.confirm().props.submitDisabled, false, "surrounding spaces are ignored");

  await card.submitConfirm();
  assert.deepEqual(card.request("apply"), plan);
  assert.ok(card.messages.at(-1)?.includes("清理完成"), card.messages.join("|"));
  assert.equal(card.scans(), 2);
});

test("a running Cursor disables the cleanup action without blocking the selection", async () => {
  const card = await fixture({ sessions: MIXED, cursorRunning: true });
  assert.equal(card.action("预览并清理").props.disabled, true);
  assert.deepEqual(card.listChecks().map((node) => node.props.checked), [true, true, false, false]);
  card.toggleSession(2, true);
  assert.deepEqual(card.listChecks().map((node) => node.props.checked), [true, true, true, false]);
});

test("arrow keys move the focused session and space toggles it", async () => {
  const card = await fixture({ sessions: MIXED });
  assert.equal(card.previewTitle(), "session empty-1");

  card.pressSession("ArrowDown");
  assert.equal(card.previewTitle(), "session orphan-1");

  card.pressSession(" ");
  assert.deepEqual(card.listChecks().map((node) => node.props.checked), [true, false, false, false]);

  card.pressSession("ArrowUp");
  card.pressSession("ArrowUp");
  assert.equal(card.previewTitle(), "session empty-1");
});

test("a plan failure is reported and never opens the confirmation", async () => {
  const card = await fixture({ sessions: MIXED, planFailure: "database is locked" });
  await card.previewPlan();
  assert.equal(card.messages.at(-1), "database is locked");
  assert.equal(card.confirm().props.open, false);
});

test("an apply failure is reported and closes the confirmation", async () => {
  const card = await fixture({ sessions: MIXED, applyFailure: "permission denied" });
  await card.previewPlan();
  card.typePhrase("DELETE");
  await card.submitConfirm();
  assert.equal(card.messages.at(-1), "permission denied");
  assert.equal(card.confirm().props.open, false);
});

test("a scan failure leaves the card without sessions and without a plan", async () => {
  const card = await fixture({ sessions: MIXED, scanFailure: "no such table: ItemTable" });
  assert.ok(card.text().includes("no such table: ItemTable"), card.text());
  assert.equal(card.listChecks().length, 0);
  assert.equal(card.action("预览并清理").props.disabled, true);
});

test("opening the Cursor panel fetches TAB settings only while open", async () => {
  const fetched: string[] = [];
  const api = {
    tabSettings: () => (fetched.push("tab"), Promise.resolve({ mode: "direct", address: "" })),
    setTabSettings: (input: any) => (fetched.push("save"), Promise.resolve(input)),
  };
  const frames = new Map<string, any>();
  let frame: any = { states: [], memos: [], effects: [], pending: [] };
  let cursor = 0;
  const hooks = {
    useState(initial: any) {
      const owner = frame;
      const index = cursor++;
      if (!(index in owner.states)) owner.states[index] = typeof initial === "function" ? initial() : initial;
      return [owner.states[index], (value: any) => { owner.states[index] = value; }];
    },
    useRef(initial: any) {
      const owner = frame;
      const index = cursor++;
      if (!(index in owner.states)) owner.states[index] = { current: initial };
      return owner.states[index];
    },
    useMemo(factory: () => any, deps: any[] = []) {
      const owner = frame;
      const index = cursor++;
      const cached = owner.memos[index];
      if (cached && deps.every((value: any, i: number) => Object.is(value, cached.deps[i]))) return cached.value;
      return (owner.memos[index] = { deps, value: factory() }).value;
    },
    useCallback(factory: any, deps: any[] = []) { return hooks.useMemo(() => factory, deps); },
    useEffect(effect: () => void, deps: any[] = []) {
      const owner = frame;
      const index = cursor++;
      const previous = owner.effects[index];
      if (previous && deps.every((value: any, i: number) => Object.is(value, previous[i]))) return;
      owner.effects[index] = deps;
      owner.pending.push(effect);
    },
  };
  const { CursorSettingsPanel } = await load("features/models/CursorSettingsPanel.tsx", {
    react: hooks,
    "../../shared/api": { api },
    "../../shared/ui/Modal": { Modal: "Modal" },
    "../../shared/ui/message": { useMessage: () => () => undefined },
    "./CursorTabSettingsCard": { CursorTabSettingsCard: "CursorTabSettingsCard" },
    "./CursorCleanupCard": { CursorCleanupCard: "CursorCleanupCard" },
  });

  const render = (open: boolean) => {
    frame = frames.get(String(open)) ?? { states: [], memos: [], effects: [], pending: [] };
    frames.set(String(open), frame);
    cursor = 0;
    const tree = CursorSettingsPanel({ open, onClose: () => undefined });
    frame.pending.splice(0).forEach((effect: () => void) => effect());
    return tree;
  };

  const closed = render(false);
  assert.equal(fetched.length, 0, "a closed panel does not read the TAB settings");
  assert.equal(closed.props.open, false);

  render(true);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.deepEqual(fetched, ["tab"]);
});
