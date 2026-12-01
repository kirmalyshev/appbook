# AGENTS.md — skill/

The Claude Code skill. `SKILL.md` drives the interview in conversation and calls the CLI in `../src/`; it holds no
logic of its own and no app's content. Installed by `appbook skill` (a symlink into `~/.claude/skills/appbook`, never
overwriting what is there); it calls the `appbook` on PATH, which `cargo install --path .` provides. A new CLI command is a line here in the same PR.
