# Spec: kanban — доска задач для агентов, не привязанная к проекту

Статус: принята 2026-10-02. Правки — по ходу работы.

## Objective

Агенты (4–6 одновременно) берут, ведут и сдают задачи на доске. Сейчас доска —
`tasks.json` в git, а запись идёт под `flock` + коммит на каждую мутацию.
Цель — отдельное приложение: SQLite как источник правды, демон как единственный
писатель, CLI и Claude Code mod как клиенты. Git остаётся только для дампа.

## Принятые решения

| # | Решение | Где принято |
|---|---|---|
| D1 | БД — источник правды. Задачи, acceptance, статусы, блокировки — локально. | чат, вариант A |
| D2 | Дамп БД → репозиторий: текстовый JSON, задачи по `id`. Последний шаг `/merge-train` (D28), один коммит на прогон. Только в одну сторону. | чат |
| D3 | `import` — только восстановление и перенос, не рабочий поток. | чат |
| D4 | Таблица событий: кто, когда, задача, поле, old, new. | чат |
| D5 | Задача = общее ядро + `fields` (JSON) по схеме доски. | чат |
| D6 | Логика проекта (`_require_qa`, `_hubs`, `domains.counts`, проверка refs) — в конфиг доски, не в ядро. | чат |
| D7 | Делаем приложение целиком. Промежуточного слоя поверх JSON нет. | чат |
| D8 | Mod: доска по cwd, все задачи + фильтр по статусу, выбор → карточка, кнопка «Взять» → `/task <id>` (D28). | чат |
| D9 | Стек — Rust (OQ1). | чат |
| D10 | `actor` = `CLAUDE_CODE_SESSION_ID` + текущая git-ветка (OQ2). | чат |
| D11 | Конфиг: файл `.kanban` в папке проекта; нет файла → `~/.config/kanban/config.yaml`. В конфиге: список папок, ссылка на хранилище (своё для каждой папки), доп. настройки. | чат |
| D12 | `kanban-tui` переделывается в read-only TUI-клиент приложения. | чат |
| D13 | Импорт истории (OQ4) — решаем в процессе. | чат |
| D14 | `.kanban` лежит в корне проекта, рядом с `.env` (OQ3a). | чат |
| D15 | В одном хранилище может быть несколько досок (OQ3b). | чат |
| D16 | Общие доски живут в мета-репозитории. Обход дерева вниз на ограниченную глубину находит доски, клиенты переключаются между ними (OQ3c). | чат |
| D17 | У доски уникальный id. Копия доски не читается как та же доска (OQ3c). | чат |
| D18 | Стек TUI (OQ9) — отложен. | чат |
| D19 | `actor` без `CLAUDE_CODE_SESSION_ID` — git author (OQ2). | чат |
| D20 | Обход вниз: 2 уровня по умолчанию (настраивается), пропуск `.git`, `node_modules`, `target`, `.claude/worktrees` (OQ3e). | чат |
| D21 | У доски ровно одна БД. `.kanban` хранит `board_id` и `folder`. Если `folder` не совпадает с реальным путём `.kanban`, это копия: клиент её игнорирует (OQ3f). | чат |
| D22 | Из git worktree `.kanban` ищется в main-checkout: `git rev-parse --git-common-dir` → его родитель (OQ3d). | чат |
| D23 | Валидаторы доски (проверка refs) вызывает демон при commit мутации (OQ5). | чат |
| D24 | `domains` и `counts` не хранятся: считаются запросом по требованию (OQ6). | чат |
| D25 | Демон стартует автоматически при первом вызове CLI, как `taskd` (OQ8). | чат |
| D26 | Валидация мутации: отдельный валидатор на каждую мутацию, параллельно, на снимке задачи. Ответ клиенту — только после проверки и записи. Писатель применяет мутацию, если `version` задачи не изменилась; иначе проверка повторяется. | чат |
| D28 | `/rtask` и `/rmerge-train` удаляются. Остаются `/task` и `/merge-train`, переписанные под новый kanban. Кнопка «Взять» в mod всегда вызывает `/task <id>` (OQ11). | ревью |
| D29 | Skills `/task` и `/merge-train` лежат в репо `kanband-herdr`, submodule `herdr/` (`herdr/skills/`). В `~/.claude/skills/` — симлинки на них. Поведение под проект описывается в карточке или в `.kanban` (OQ11). | ревью |
| D30 | Вьюер — mod herdr-app (`herdr/herdr-mod/`) в отдельной вкладке, не TUI и не отдельный GUI. Заменяет `kanban-tui`. Пересмотрено 2026-11-16: было «отдельный crate `kanban-gui` на GPUI» (gui-1 → divergence, gui-2). Claude Code mod остаётся (OQ12). | чат |
| D27 | Глобальная валидация всей доски — только шагом merge-train. Ошибки получает агент merge-train: исправляет на месте или заводит карточку (OQ10). | чат |
| D31 | Доска, чьи `repos` лежат вне её `folder` (мета-доска), объявляется в `discovery.include` глобального конфига. Такой `.kanban` грузится при любом cwd и попадает в выдачу, если корень cwd лежит в `folder` или в `repos.*.path`. Нет файла или копия — предупреждение (core-3, migr-3). | чат |
| D33 | Связь «карточка ↔ агент» — метки терминала herdr-core. `kanban take` при `$HC_TERMINAL_ID` вызывает `hc label $HC_TERMINAL_ID kanban.card=<id> kanban.board=<board_id>`. Схема БД не меняется. Метку никто не снимает: связь живёт столько же, сколько терминал. Mod читает метки через `terminals()` (cli-3, OQ12). | чат |
| D34 | Mod herdr-app лежит в репо `kanband-herdr`, submodule `herdr/` (`herdr/herdr-mod/`), в `~/.config/herdr-app/mods/kanban` — симлинк, как skills в D29. Окно не следит за файлами за симлинком: после правки mod — пересоздать симлинк (gui-2). `kanban` для mod — симлинк `~/.local/bin/kanban`: `exec` берёт login-окружение без `~/.zshrc`. | чат |
| D32 | `default` поля применяется не только в `add`: у карточек без ключа поля с `default` демон дозаполняет значение при первом обращении к доске после старта или смены набора `default` в `.kanban` (и после `import`). Ключ с явным `null` не трогается. Событие — одно на поле: `op = backfill`, `task_id` NULL, `actor = kanband`, `new = {value, tasks}`. Иначе новое поле с `default` невидимо для фильтра `--field` и для skills, читающих `repo` карточки. | чат |

## Tech Stack

- Rust, edition 2024, cargo 1.96 — как `~/code/taskd` (axum, release-профиль `opt-level = "z"`, `lto`).
- SQLite ≥ 3.45 через `rusqlite`, режим WAL, одно пишущее соединение в демоне.
- Демон: HTTP на Unix socket (`$XDG_RUNTIME_DIR/kanban/kanban.sock`).
- Mod: TypeScript, Claude Code plugin API (сборка 2.1.287), `$.http.fetch({ socketPath })`.
- TUI: см. OQ9.

## Конфигурация (D11)

Поиск конфига для cwd:

1. `.kanban` в cwd — правила поиска вверх по дереву см. OQ3a.
2. `discovery.include` из `~/.config/kanban/config.yaml` — доски, чьи `folder` или
   `repos.*.path` содержат корень cwd (D31).
3. Ни одной доски — доски `~/.config/kanban/config.yaml` по `folder`.

Черновик формата:

```yaml
# ~/.config/kanban/config.yaml
storages:
  repka: { path: ~/.local/share/kanban/repka.db }
boards:
  repka-back:
    storage: repka
    folders: [~/gitlab-biocad/repka-back-fastapi]
    export: ~/gitlab-biocad/repka-back-fastapi/docs/kanban/tasks.json
  repka-meta:
    storage: repka
    folders: [~/gitlab-biocad/repka, ~/gitlab-biocad/repka-front, ~/gitlab-biocad/repka-back-fastapi]
    export: ~/gitlab-biocad/repka/docs/kanban/tasks.json
```

Демон держит по одному соединению на каждое хранилище из конфигов.

`.kanban` в корне проекта (D14, D21):

```yaml
# ~/gitlab-biocad/repka/.kanban
board_id: 6f1c2e0a-…        # UUID, создаётся при `kanban init`
folder: ~/gitlab-biocad/repka
storage: ~/.local/share/kanban/repka.db
```

Копия `.kanban` в другой папке: `realpath(folder) != realpath(dirname(.kanban))` → игнор.

Репозитории доски — `repos:` (OQ11). Ядро читает только `path` и `integration_branch`.
Остальные ключи необязательные: их исполняют skills `/task` и `/merge-train`, CLI отдаёт
их в `kanban boards --json`.

```yaml
repos:
  back:
    path: ~/gitlab-biocad/repka-back-fastapi
    integration_branch: qa
    preflight: ["…"]        # /task до take, /merge-train до мержей репо; ненулевой exit — стоп
    setup: ["…"]            # /task в новом worktree до первой правки
    gates: ["just parity test tests/parity/{domain}", "just lint"]   # /task перед ready
    regression: ["just parity test", "just lint"]                    # /merge-train после очереди
    procedure: [.claude/kanban-procedure.md]   # проектные шаги, BLOCKING для обоих skills
```

## Архитектура

```
agent ── kanban CLI ──┐
mod (сайдбар) ────────┼── HTTP / Unix socket ──> kanband ──> SQLite (WAL)
kanban-tui ───────────┘                            │
                                                   ├─ events (seq) ──> GET /events?since=N (long-poll)
                                                   └─ export ──> <repo>/docs/kanban/tasks.json
```

- Только `kanband` пишет в БД. Мутация — операция в транзакции `BEGIN IMMEDIATE`:
  точечное чтение строк карточки → предусловия → `UPDATE`/`INSERT`/`DELETE` →
  `events` → commit (`crates/kanban-core/src/store/ops.rs`). Доска целиком в память
  не грузится; целиком её читают только `export`, `/board`, `/validate`.
- Инварианты держит схема: CHECK, FK (блокер → карточка или эпик), триггеры
  (`crates/kanban-core/src/store/schema.rs`). Предусловия операций дают понятный текст
  раньше, схема — страховка от любой записи в обход.
- С валидаторами (D26): `prepare` выполняет операцию и откатывает её → валидаторы
  параллельно, без лока → `commit` повторяет операцию, если `version` затронутых
  карточек не изменилась.
- Чтение — запросами: `/task`, `/tasks` с фильтром в SQL; `domains.counts` — `GROUP BY` (D24).
- `events.seq` — монотонный курсор. Клиент держит `since` и получает
  события после него. Это и есть push для mod и TUI.
- ⚠️ `$.http.fetch` отдаёт ответ после чтения всего тела. Поэтому для mod —
  long-poll, а не SSE (проверено в `claude-code.d.ts`, `http.fetch`).

## Модель данных

Схема — `crates/kanban-core/src/store/schema.rs`. Таблицы: `boards` (meta), `epics`,
`domains` (ручная часть), `tasks` (ядро + `fields` JSON + `version`), `blockers`
(`blocker_task` XOR `epic`, оба под FK), `acceptance`, `events`.

Что гарантирует схема, а не код:

| Инвариант | Механизм |
|---|---|
| статус из списка; acceptance `open`/`met` | CHECK |
| `to_merge` ⇒ `branch` | CHECK |
| `met` ⇒ `check`, `open` ⇒ без `check` | CHECK |
| блокер существует (карточка или эпик) | FK |
| блокер не закрыт | триггер на INSERT blockers |
| закрытая карточка не в чужом `blocked_by` | триггер на UPDATE status |
| `to_merge` ⇒ все пункты acceptance `met` | триггер на UPDATE status |
| `todo` ⇒ нет пунктов `met` | триггеры на tasks и acceptance |

## Commands

CLI повторяет команды текущих `kanban.py`. 16 команд, набор одинаков на обеих досках; `sync` убран (D24), остаётся 15:

```
kanban take <id> | ready <id> | unready <id> | reset <id> | done <id>
kanban diverge <id> --note … | block <id> --by <label> | unblock <label>
kanban acceptance-add <id> --text … | acceptance-met <id> --index N --check … | acceptance-clear <id>
kanban add --domain D [--field k=v …] --title T | edit <id> [...]
kanban show <id> [--json] | list [--status S] [--domain D] [--field k=v]
kanban export [--commit]       # новое: дамп в репозиторий доски
kanban import <tasks.json>     # новое: восстановление
kanban events [--since N] [--task id]   # новое: журнал
kanban validate                # новое: глобальная проверка доски (D27)
```

Доска выбирается флагом `--board` или по cwd (OQ3). Источник:
`repka-back-fastapi/scripts/kanban.py:547-594`, `repka/scripts/kanban.py:587-635` (оба удалены: migr-2, migr-3).

## Инварианты (переносятся в ядро)

Источник: `repka-back-fastapi/scripts/docs_status.py:306-331`.

- id уникален в доске.
- `blocked_by` ссылается на существующий id или на `epic:*` из конфига доски.
- `to_merge` → `branch` не пустой, все пункты acceptance в `met`, список не пуст.
- `todo` → нет пунктов acceptance в `met` (`reset` их снимает).
- Переходы статусов — как в `apply_*` (`kanban.py:191-331`).

В конфиг доски (D6), не в ядро:

- проверка `fastapi_ref` / `django_ref` по файлам (`docs_status.py:219`);
- guard ветки `qa` (`kanban.py:102`) — в новом мире не нужен, git не участвует;
- `domains.counts` и `_hubs` — вычисляются при `export`.

## Testing

- Ядро (переходы, инварианты) — unit-тесты на чистых функциях, как сейчас `apply_*`.
- Контрактный тест миграции: `import` текущего `tasks.json` → `export` →
  результат равен исходнику (кроме `meta.generated`). Обе доски.
- Конкурентность: 6 параллельных клиентов, 600 мутаций — нет потерь, `seq` без дыр.
- Mod: `claude plugin test`, `claude plugin validate`, `tsc -p`.

## Project Structure

Cargo workspace по образцу `~/code/taskd/Cargo.toml`:

```
~/code/kanban/
  Cargo.toml                   # workspace
  docs/specs/kanban-app.md     # эта спека
  crates/kanban-core/          # модель, переходы, инварианты, конфиг (D11), SQL-миграции
  crates/kanband/              # демон: HTTP на Unix socket, long-poll /events
  crates/kanban/               # CLI
  mod/                         # Claude Code plugin: .claude-plugin/, hooks/, types/
  herdr/                       # submodule kanband-herdr
    herdr-mod/                 # mod herdr-app: доска во вкладке (D30, D34)
    skills/                    # task, merge-train (D29), симлинки в ~/.claude/skills/
```

## Миграция потребителей

| Потребитель | Что меняется |
|---|---|
| `repka-back-fastapi/scripts/kanban.py` | удаляется или становится обёрткой `kanban --board repka-back` |
| `repka/scripts/kanban.py` | удалён вместе с `kanban_validate.py` и `repos.json`; проверка refs — валидатор `repka/scripts/check_kanban_refs.py` (migr-3) |
| `repka-back-fastapi/scripts/docs_status.py` | `validate_kanban` уходит в ядро; проверка refs — валидатор доски (OQ5) |
| `.pre-commit-config.yaml:150`, `justfile:900` | проверка kanban-части убирается или читает дамп |
| `docs/kanban/index.html` ×2 | удалены (migr-2, migr-3); вьюер — Claude Code mod и mod herdr-app |
| `~/code/kanban-tui/tui.py` | заменяется mod herdr-app (D30) |
| `/task` (`repka-back-fastapi/.claude/commands/task.md`) | вызовы `uv run python scripts/kanban.py` → `kanban` |
| `/merge-train` | + шаги `kanban validate` → исправление или карточка → `kanban export --commit` |
| `~/.claude/skills/rtask/SKILL.md` | удалён (D28, migr-3); логика двух реп — режим пары `/task` + `repos` в `repka/.kanban`, шаги фронта — `repka-front/.claude/kanban-procedure.md` |
| `~/.claude/skills/rmerge-train/SKILL.md` | удалён (D28, migr-3) |
| `docs/kanban/README.md` ×2 | переписаны под CLI `kanban` (migr-2, migr-3) |

## Code Style

- Rust: переходы — чистые функции в `kanban-core` без I/O, по смыслу как
  `apply_*` в `kanban.py:181`:

  ```rust
  pub fn take(board: &Board, id: &str) -> Result<Mutation, KanbanError>
  ```

  Переходу нужен снимок доски, а не одной карточки: `done`, `unblock`, `diverge`
  и `add` читают другие карточки. `Mutation` = `op` + `summary` + `Vec<Change>`
  (task, field, old, new). `actor` и время ставит демон при записи в `events`.
  Тесты переходов не требуют БД (`crates/kanban-core/tests/transitions.rs`).
- Общие типы — в `kanban-core`, как `taskd-core` в `~/code/taskd`.
- TypeScript mod: по примерам plugin-authoring (`atom`/`read`/`update`, `$.ui.resolve(e)`).

## Git Workflow

- Репозиторий `~/code/kanban`, ветка `main`, коммиты `<type>: <description>`.
- Правки в `repka*` и skills — отдельными ветками в своих репозиториях, после готовности приложения.

## Boundaries

### ✅ Always do
- Мутация только через демон, одна транзакция на команду.
- Каждая мутация пишет событие в `events`.
- Ошибка инварианта → отказ, exit 1, БД не меняется.

### ⚠️ Ask first
- Изменение схемы SQLite после первой миграции реальных досок.
- Правки в `repka-back-fastapi`, `repka`, `~/.claude/skills/*`.
- Удаление старых `kanban.py`.

### 🚫 Never do
- Писать в SQLite не из демона.
- Коммитить файл БД в git.
- Менять `tasks.json` в репозиториях руками или в обход `export`.

## Acceptance criteria

- [x] `import` обеих досок → `export` даёт JSON, равный исходнику по смыслу; `domains` — с точным порядком ключей. `branch: null` в дампе не пишется (поля нет). Порядок ключей карточки — `dump.key_order`. Тест: `crates/kanban-core/tests/round_trip.rs`.
- [ ] 15 команд CLI проходят те же предусловия, что `apply_*` в `kanban.py` (тесты на каждый переход).
- [x] 6 параллельных клиентов × 100 мутаций разных карточек: все события в `events`, `seq` без дыр, инварианты держатся. Правки одной карточки одновременно — не сценарий нагрузки; редкие пересечения (`done`/`unblock` по чужим карточкам) решают повторы по `version`.
- [x] `/events` (long-poll) возвращает событие ≤ 100 ms после commit мутации.
- [x] ~~`index.html` обеих досок открывает дамп без правок.~~ Снято: `index.html` удалены (migr-2, migr-3).
- [ ] Mod: в `repka-back-fastapi` показывает доску бэка, в других местах — мета-доску (OQ3).
- [ ] Mod: фильтр по статусу; выбор задачи открывает карточку (note, status, acceptance + state).
- [ ] Mod: кнопка «Взять» запускает `/task <id>`; карточка обновляется без ручного действия.
- [ ] `/merge-train` заканчивается одним коммитом дампа.

## Open Questions

**OQ1. Язык и стек.** Decision: Rust (D9). Инварианты `apply_*` переписываются;
контрактный тест import→export страхует перенос.

**OQ2. `actor`.** Decision: `CLAUDE_CODE_SESSION_ID` + git-ветка cwd (D10);
без переменной — git author (D19). Переменная есть в env Bash-вызовов агента
(проверено в сессии 2.1.287).

**OQ3. Привязка cwd → доска.** Decision: через конфиг (D11), `.kanban` в корне
проекта (D14), несколько досок в хранилище (D15), обход вниз + переключатель (D16),
уникальный id доски (D17). Открыто:
- **OQ3d.** Decision: D22, по образцу `_main_checkout` (`repka-back-fastapi/scripts/kanban.py:79`).
- **OQ3e.** Decision: D20.
- **OQ3f.** Decision: D21. Сравнение путей — после `realpath` (симлинки, `~`).
- **OQ3g.** Мета-доска из checkout-ов своих репозиториев. Decision: D31.

**OQ4. Импорт истории.** Decision: решаем в процессе (D13).

**OQ5. Валидаторы доски (проверка refs по файлам).**
Decision: D23, D26. Поток одной мутации:

1. Демон читает снимок задачи и её `version`.
2. Валидатор проверяет снимок с изменением. Валидаторы разных мутаций работают параллельно.
3. Писатель (один) в транзакции сравнивает `version`. Совпала → запись + событие, `version + 1`.
   Не совпала → шаг 1 заново (лимит повторов в конфиге).
4. Клиент получает `ok` или exit 1.

У вызова валидатора есть таймаут (в конфиге доски). По таймауту мутация отклоняется.
Схема: `tasks.version INTEGER NOT NULL DEFAULT 0`.

**OQ10. Глобальная валидация.** Decision: D27.
- Команда: `kanban validate [--board B]` — отчёт по всей доске, exit 1 при ошибках.
- Шаги в конце `/merge-train`:
  1. `kanban validate`;
  2. ошибка → агент исправляет на месте или делает `kanban add` с карточкой;
  3. `kanban export --commit` — дамп уже без исправленных ошибок.

**OQ6. `domains` и `counts`.**
Decision: D24. `GROUP BY` по `tasks` на ~1000 строк занимает миллисекунды,
кэш не нужен. Команда `sync` удаляется. `export` пишет `domains` в дамп для `index.html`.

**OQ7. `kanban-tui`.** Decision: read-only TUI-клиент демона (D12).

**OQ9. Стек TUI.**
Options:
1. Rust (ratatui) в этом же workspace — один стек, общие типы с ядром; текущий `tui.py` (26 KB, Textual) переписывается.
2. Python + Textual — правится существующий `tui.py`: источник данных `tasks.json` → long-poll демона.
Decision: GPUI (D30), см. OQ12.

**OQ11. Единые `/task` и `/merge-train`.** Decision: D28, D29.
- Поведение под проект: `.kanban` задаёт правила доски по умолчанию (`repos.<repo>`:
  `preflight`, `setup`, `gates`, `regression`, `procedure`), карточка их уточняет для
  своей задачи: при конфликте побеждает карточка.
- Шаги, которые не сводятся к списку команд (пауза генератов, перегенерация артефактов,
  журнал прогонов), — в markdown-файлах `procedure` репозитория. Валидатор их не проверяет.
- ⚠️ `repka-back-fastapi/.claude/commands/task.md` и `merge-train.md` носят те же имена,
  что и глобальные skills. Их нужно удалить при миграции, иначе в проекте будет два `/task`.

**OQ12. Вьюер.** Decision: D30, D33, D34. Mod herdr-app (JS, `gpui-kit`, API в
`~/.config/herdr-app/herdr.d.ts`) открывается через `tab.new {mod}`. Колонки по статусу.
Колонка — виртуальный `list` (`gpui-kit`): рисуются только видимые карточки (доска repka — 1212 карточек).
На карточке — агент из `terminals()` с меткой `kanban.card` и его `status`.
Данные: `watchFolder(<папка storage>)` → `exec("kanban", ["list", "--json"])`. В папке лежат базы
нескольких досок: перезагрузка — только если в пачке путей есть файл базы этой доски, его `-wal`/`-shm`
или корень папки (`dbChanged`).
«Открыть агента» → `agent.focus`. «Запустить» → `tab.new {argv: ["claude"], task: "/task <id>", folder}`.
Клик открывает карточку в модалке: копия mod в оверлее (`openOverlay {kind: "dialog", props: {card, board}}`).
Строка `list` не держит обработчики и поля ввода, поэтому карточка не раскрывается в колонке.
Копия грузит только переданную доску и сама следит за её базой. Esc отменяет правку, иначе закрывает модалку.
В модалке: «Править» (title, note, поля доски из `fields` →
`kanban edit`, «Сохранить»/«Отмена»/Esc), переходы (todo: take/diverge; in_progress: reset/diverge;
to_merge: unready/reset; `done` — из любого статуса вторым кликом, core-4 → divergence),
«+ критерий» (`acceptance-add`), «+ блокер» (`block`), ✕ у блокера (`unblock <label> --id <card>`).
Для mod CLI отдаёт `fields` в `boards --json`. ⚠️ `unblock --id` требует демона той же сборки:
старый демон поле `id` игнорирует и снимает метку со всех карточек — после обновления перезапустить `kanband`.
Вид — форма paper-md (радиус 2, рамка 1.5, подписи в верхнем регистре, шрифты Anka/Coder и
Annotation Mono Comic Cyrillic, `FONT_SCALE`), цвета — тема herdr.
Проверка: `herdr-app check herdr/herdr-mod/`, `herdr-app shot`.
Доска — по папке space, где открыта вкладка (`panes()` → `mod == "kanban"` → space); несколько
досок — переключатель в шапке. Запасной опрос — 10 с. Тесты чистой логики: `bun test herdr/herdr-mod`.
Установка:
```bash
ln -sfn ~/code/kanban/herdr/herdr-mod ~/.config/herdr-app/mods/kanban
ln -sfn ~/code/kanban/target/release/kanban ~/.local/bin/kanban
herdr-app do tab.new '{"mod":"kanban","name":"kanban"}'
```

**OQ8. Запуск демона.**
Decision: D25. Mod запускает демон тем же путём: `$.process.run(["kanban", "daemon", "ensure"])`
при `session.start`.

## Non-Goals

- Веб-UI вместо `index.html`.
- Многопользовательский доступ по сети, авторизация.
- Двусторонняя синхронизация дамп ↔ БД.
- Новые рабочие потоки сверх объединения `/task`/`/rtask` и `/merge-train`/`/rmerge-train` (D28).
