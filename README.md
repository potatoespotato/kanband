# kanband

A task board for coding agents. Several agents take, work on and hand over
cards at the same time; SQLite is the source of truth and one daemon is the
only writer.

```
agent ── kanban CLI ─────┐
herdr tab ── kanban CLI ─┼── HTTP over a Unix socket ──> kanband ──> SQLite (WAL)
Claude Code plugin ──────┘
```

A card goes `todo → in_progress → to_merge → done`. It carries acceptance
criteria, and each one is closed with evidence. Cards can block each other.

## Layout

| Path | What it is |
|---|---|
| `crates/kanban-core` | model, transitions, config, storage |
| `crates/kanband` | the daemon |
| `crates/kanban` | the CLI |
| `mod/` | Claude Code plugin: board in the sidebar |
| `herdr/` | submodule [kanband-herdr](https://github.com/potatoespotato/kanband-herdr): board in a herdr tab, skills `/task` and `/merge-train` |

## Build

```sh
git clone --recurse-submodules https://github.com/potatoespotato/kanband.git
cd kanband
cargo build --release
ln -s "$PWD/target/release/kanban" ~/.local/bin/
```

Already cloned, or working in a new `git worktree`? Run `git submodule update --init`.

The daemon starts by itself on the first CLI call: `kanban` looks for `kanband`
next to its own binary.

## Use

```sh
kanban init        # creates .kanban in the project root
kanban add --domain api --title "Paginate the list"
kanban list
kanban take api-1
kanban --help
```

The board is found by the current directory. CLI messages and the
[spec](docs/specs/kanban-app.md) are in Russian.

## License

MIT
