//! Схема хранилища. Инварианты доски держит она сама: CHECK, FK и триггеры.
//! Триггеры — страховка: операции проверяют предусловия раньше и дают понятный текст.

/// Миграции по порядку; `PRAGMA user_version` = число применённых.
pub const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE boards (
  id TEXT PRIMARY KEY,
  meta TEXT NOT NULL CHECK (json_valid(meta)),
  updated_at TEXT NOT NULL
);

CREATE TABLE epics (
  board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  label TEXT NOT NULL CHECK (label LIKE 'epic:%'),
  description TEXT NOT NULL,
  position INTEGER NOT NULL,
  PRIMARY KEY (board_id, label)
);

-- Ручная часть domains[]; counts и gaps считаются запросом (D24).
CREATE TABLE domains (
  board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  key TEXT NOT NULL,
  position INTEGER NOT NULL,
  manual TEXT NOT NULL CHECK (json_valid(manual)),
  PRIMARY KEY (board_id, key)
);

CREATE TABLE tasks (
  board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  id TEXT NOT NULL,
  position INTEGER NOT NULL,
  domain TEXT NOT NULL,
  title TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('todo', 'in_progress', 'to_merge', 'done', 'divergence')),
  branch TEXT,
  note TEXT NOT NULL,
  fields TEXT NOT NULL CHECK (json_valid(fields) AND json_type(fields) = 'object'),
  has_acceptance INTEGER NOT NULL CHECK (has_acceptance IN (0, 1)),
  taken_by TEXT,
  taken_at TEXT,
  version INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (board_id, id),
  CHECK (status <> 'to_merge' OR coalesce(branch, '') <> '')
);
CREATE INDEX tasks_status ON tasks(board_id, status);
CREATE INDEX tasks_domain ON tasks(board_id, domain);

-- blocked_by: ровно одно из blocker_task / epic, и оно существует (FK).
CREATE TABLE blockers (
  board_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  position INTEGER NOT NULL,
  blocker_task TEXT,
  epic TEXT,
  label TEXT GENERATED ALWAYS AS (coalesce(blocker_task, epic)) VIRTUAL,
  CHECK ((blocker_task IS NULL) <> (epic IS NULL)),
  FOREIGN KEY (board_id, task_id) REFERENCES tasks(board_id, id) ON DELETE CASCADE,
  FOREIGN KEY (board_id, blocker_task) REFERENCES tasks(board_id, id) ON DELETE CASCADE,
  FOREIGN KEY (board_id, epic) REFERENCES epics(board_id, label) ON DELETE CASCADE
);
CREATE UNIQUE INDEX blockers_unique ON blockers(board_id, task_id, label);
CREATE INDEX blockers_by_task ON blockers(board_id, blocker_task);
CREATE INDEX blockers_by_epic ON blockers(board_id, epic);

CREATE TABLE acceptance (
  board_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  idx INTEGER NOT NULL CHECK (idx >= 1),
  text TEXT NOT NULL CHECK (trim(text) <> ''),
  check_ref TEXT,
  state TEXT NOT NULL CHECK (state IN ('open', 'met')),
  CHECK ((state = 'met' AND trim(coalesce(check_ref, '')) <> '') OR (state = 'open' AND check_ref IS NULL)),
  PRIMARY KEY (board_id, task_id, idx),
  FOREIGN KEY (board_id, task_id) REFERENCES tasks(board_id, id) ON DELETE CASCADE
);

CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  board_id TEXT NOT NULL,
  task_id TEXT,
  at TEXT NOT NULL,
  actor TEXT NOT NULL,
  op TEXT NOT NULL,
  field TEXT,
  old TEXT,
  new TEXT
);
CREATE INDEX events_board_seq ON events(board_id, seq);

CREATE TRIGGER blockers_not_closed BEFORE INSERT ON blockers
WHEN NEW.blocker_task IS NOT NULL AND (
  SELECT status FROM tasks WHERE board_id = NEW.board_id AND id = NEW.blocker_task
) IN ('done', 'divergence')
BEGIN SELECT RAISE(ABORT, 'инвариант: blocked_by ссылается на закрытую карточку'); END;

CREATE TRIGGER tasks_close_without_dependents BEFORE UPDATE OF status ON tasks
WHEN NEW.status IN ('done', 'divergence') AND EXISTS (
  SELECT 1 FROM blockers WHERE board_id = NEW.board_id AND blocker_task = NEW.id
)
BEGIN SELECT RAISE(ABORT, 'инвариант: закрытая карточка осталась в чужом blocked_by'); END;

CREATE TRIGGER tasks_to_merge_needs_met_acceptance BEFORE UPDATE OF status ON tasks
WHEN NEW.status = 'to_merge' AND (
  NOT EXISTS (SELECT 1 FROM acceptance WHERE board_id = NEW.board_id AND task_id = NEW.id)
  OR EXISTS (SELECT 1 FROM acceptance WHERE board_id = NEW.board_id AND task_id = NEW.id AND state = 'open')
)
BEGIN SELECT RAISE(ABORT, 'инвариант: to_merge с незакрытым acceptance'); END;

CREATE TRIGGER tasks_todo_without_met BEFORE UPDATE OF status ON tasks
WHEN NEW.status = 'todo' AND EXISTS (
  SELECT 1 FROM acceptance WHERE board_id = NEW.board_id AND task_id = NEW.id AND state = 'met'
)
BEGIN SELECT RAISE(ABORT, 'инвариант: todo с закрытыми пунктами acceptance'); END;

CREATE TRIGGER acceptance_met_not_on_todo BEFORE UPDATE OF state ON acceptance
WHEN NEW.state = 'met' AND (
  SELECT status FROM tasks WHERE board_id = NEW.board_id AND id = NEW.task_id
) = 'todo'
BEGIN SELECT RAISE(ABORT, 'инвариант: todo с закрытыми пунктами acceptance'); END;
"#,
    // Время создания. ADD COLUMN NOT NULL требует константу по умолчанию; старым строкам — updated_at.
    r#"
ALTER TABLE tasks ADD COLUMN created_at TEXT NOT NULL DEFAULT '';
UPDATE tasks SET created_at = updated_at;
"#,
];
