# Private build changes
- Auto-update removed: tauri-plugin-updater dependency and config deleted; check_update returns no update, install_update errors, the background `--update` run exits immediately.
- Dock never schedules or starts an update (UPDATES_DISABLED = true in apps/dock/src/app/lifecycle.rs).
- Defaults: check_updates=false, auto_update=false, ai_usage=false (no reading of Claude/Codex/Gemini tokens unless you turn it on).
- Unsigned build: Windows SmartScreen will warn.
