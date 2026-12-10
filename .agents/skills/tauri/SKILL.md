---
name: tauri
description: Index for Tauri v2 desktop development in this repository: core concepts, configuration, IPC, windows, security, builds, and the plugins actually used (autostart, clipboard, opener, single-instance, system tray).
license: Apache-2.0
---
## When to use this skill

Use this skill as the **primary entry point** for any Tauri-related request. It serves as a "Total Index" that routes you to the sub-skills matching this desktop app's actual stack.

**Why?**
- **Token Efficiency**: Each sub-skill contains local `examples/` and `templates/` directories, providing detailed, offline-ready documentation without expensive network searches.
- **Tauri v2 Ready**: All sub-skills are updated for Tauri v2.0+ (plugins, capabilities, permissions).

## How to use this skill

1.  **Identify Intent**: Determine if the user needs core app configuration, IPC, window/security work, or one of the plugins this app actually uses.
2.  **Route**: Invoke the specific sub-skill listed below.
3.  **Explore**: Inside the sub-skill, use `examples/` and `templates/` for step-by-step guides and permission configs.

### Sub-skill Map

**Core & Lifecycle**
- `tauri-concept`: Architecture concepts, process model, IPC isolation.
- `tauri-setup`: Environment prerequisites and setup.
- `tauri-config`: `tauri.conf.json`, lifecycle, CSP.
- `tauri-ipc`: Frontend `invoke`, Rust commands, type-safe bindings.
- `tauri-window`: Window creation, custom titlebar, lifecycle.
- `tauri-security`: Capabilities, scope, ACL-based permissions.
- `tauri-framework-security`: Security model and baseline hardening.
- `tauri-framework-upgrade`: Upgrading Tauri v2.
- `tauri-build`: Production builds, signing, distribution artifacts.
- `tauri-app-develop`: Daily development workflow (dev, build, debug).
- `tauri-app-plugin-permissions`: Plugin permission authoring and capability generation.

**Plugins in use**
- `tauri-app-autostart`: Launch app on system login.
- `tauri-app-clipboard`: Read/write to system clipboard.
- `tauri-app-opener`: Open URLs/files in default apps.
- `tauri-app-single-instance`: Prevent multiple app instances.
- `tauri-app-system-tray`: System tray icon and menu.

## Examples and Templates

**Global Examples** (General Architecture)
- `examples/start/`: Introduction and Quick Start.
- `examples/guide/`: Architecture, Frontend/Backend patterns.
- `examples/reference/`: CLI and configuration reference.
- `api/`: Core Tauri API notes.
- `templates/`: Project, command, window, configuration, event, and installation templates.

## Keywords

Tauri, tauri v2, rust, desktop app, plugins, capabilities, permissions, system tray, ipc, events, commands, window customization

## References

- https://v2.tauri.app/llms.txt

