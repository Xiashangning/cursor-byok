---
name: model-selection
description: Implement and review desktop selection of configured models through the unified grouped ModelSelect component. Use when adding or changing model dropdowns, model filters, Commit model settings, single-model selection, multi-model selection, provider grouping, or configured-model option construction under apps/desktop.
---

# Model Selection

Use one presentation component for every UI that selects from already configured models:

```text
apps/desktop/src/
├── shared/ui/
│   ├── ModelSelect.tsx             # Single/multiple selection behavior and grouped floating menu
│   └── ModelSelect.module.scss     # Trigger, provider headers, checkbox rows, and footer
├── shared/utils/
│   └── modelProvider.ts            # Built-in model provider display name
└── features/
    ├── home/                        # Builds overview multi-select options
    └── settings/                    # Builds Commit destination + custom model options

server/src/
├── cursor/services/commit_message.rs # Commit mode dispatch; validates the custom destination against the model directory
├── provider/router.rs                # Routes configured model IDs to built-in or plugin providers
└── plugin/registry.rs                # Resolves plugin model IDs and executes plugin streams
```

## Component boundary

- Use `ModelSelect` when choosing one or more existing configured models.
- Use the generic `Select` only for non-model enums such as Commit's destination mode; never for configured-model selection.
- Do not implement another model dropdown, reuse generic `Select` for model choice, or add a compatibility wrapper for configured-model selection.
- Keep `ModelSelect` presentation-only. Pages own model/plugin state, option construction, filtering, and persistence.
- Keep editable model-ID entry in `Combobox`; creating or editing a model identifier is input, not configured-model selection.
- Delete replaced model-selection components, exports, styles, helpers, and compatibility paths once references are gone.

## Option contract

Construct every `ModelSelectOption` with:

- `value`: stable persisted/request identifier. Built-in models use `model_hash`; plugin models use plugin model `id`.
- `label`: user-facing model display name.
- `group`: supplier display name.
- `icon`/`iconSrc`: model/provider icon when available.

For built-in models, derive `group` with `modelProviderName(model)`. It uses the configured `group_name` first and the API hostname otherwise. For plugin models, use the localized provider display name.

Preserve source order within each supplier. The first occurrence of a supplier determines group order.

## Modes

```text
Single owner value: string
    └── <ModelSelect mode="single"> ── choose one ── close ── persist

Multiple owner value: string[]
    └── <ModelSelect mode="multiple"> ── toggle many ── remain open ── apply/filter
```

- Both modes render classic checkbox controls in option rows.
- Single mode allows exactly one checked option and closes immediately after selection.
- Multiple mode supports toggling, clearing, selecting all, and selecting none.
- In multiple mode, every supplier header has a checkbox: unchecked means none selected, checked means all selected, and indeterminate means some selected. Toggling it selects or clears that supplier.
- Indent child model rows relative to their supplier header so hierarchy remains visible.
- Commit uses an independent two-state destination control: `direct` and `custom`. `direct` is not a model option and must not be represented by an empty `ModelSelect` value.
- Commit renders `ModelSelect` only in `custom` mode, uses single mode, and offers every configured and enabled model: built-in models that are non-draft with a non-empty `base_url` and `api_key`, plus plugin models whose provider is configured and that are not disabled. Do not exclude either source.
- `custom` persists the destination with the same identity fields every other selector uses: built-in models persist `model_hash`, plugin models persist the plugin model `id`. `direct` sends an empty `model_id` and empty `parameters`.
- Commit settings follow the settings-card edit-state pattern: read mode shows the persisted destination, Edit creates a local draft of both mode and model, selection only changes that draft, Cancel restores the persisted values, and Save persists once before returning to read mode.
- A persisted `custom` selection that no longer resolves stays visible and is labelled unavailable; it never silently switches to `direct` or to another model, and its save stays disabled until the user picks a live model. The server still fail-closes such a destination.
- Overview filtering uses multiple mode.

## Floating-menu invariants

Also apply the project `floating-ui` and `frontend` skills:

- Render the menu through a body portal and position it with `@floating-ui/dom`.
- Keep supplier headers and checkbox options inside the virtualized list; keep multi-select bulk actions outside it.
- Close on Escape and outside pointer interaction, then restore trigger focus.
- Preserve `aria-expanded`, `aria-controls`, `aria-haspopup`, listbox semantics, and multi-select semantics.
- Keep the trigger's open/focus border visible while the portaled menu owns focus.

## Review checklist

- Search the repository for old model-selection components and zero-reference model option helpers; delete them instead of retaining fallbacks.
- Confirm all configured-model selectors import `shared/ui/ModelSelect`.
- Confirm no feature implements checkbox selection, supplier grouping, portal positioning, or bulk actions independently.
- Confirm single/multiple value types cannot be mixed.
- Confirm Commit exposes exactly `direct` / `custom`, only `custom` renders `ModelSelect`, and no `直连` pseudo-model is offered.
- Confirm `custom` candidates include both configured built-ins and configured/enabled plugin models, and that `direct` payloads clear `model_id` and `parameters`.
- Confirm an unresolvable `custom` selection is shown as unavailable and cannot be saved, and is never replaced by another destination or model.
- Confirm supplier labels are based on supplier identity, not request protocol type.
- Follow the user's validation instruction; when automated tests are not requested, report manual checks without running test or build commands.
