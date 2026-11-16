// Чистая логика доски (D30, D33): без импортов herdr, тестируется `bun test herdr-mod`.

export const MOD = "kanban";

/** Порядок колонок; статус вне списка уходит в последнюю колонку «прочее». */
export const COLUMNS = ["todo", "in_progress", "to_merge", "divergence", "done"];

const RANK = { blocked: 4, done: 3, working: 2, idle: 1 };

/** Папки space, где открыта вкладка этого mod (D30: доска — по папке space). */
export function hostSpaces(panes, spaces) {
  const tabs = new Set(panes.filter((p) => p.mod === MOD).map((p) => p.tab));
  return spaces
    .filter((s) => s.machine == null && s.tabs.some((t) => tabs.has(t.id)))
    .map((s) => ({ id: s.id, name: s.name, folder: s.folder }));
}

/** Доски из `kanban boards --json` нескольких папок, без повторов по board_id. */
export function mergeBoards(lists) {
  const seen = new Map();
  for (const { space, boards } of lists) {
    for (const b of boards) if (!seen.has(b.board_id)) seen.set(b.board_id, { ...b, space });
  }
  return [...seen.values()];
}

/** Файл базы доски: верхний ключ `storage:` в `.kanban`; null, если ключа нет. */
export function storageFile(configText, home) {
  const line = (configText ?? "").split("\n").find((l) => /^storage:\s*\S/.test(l));
  if (!line) return null;
  const raw = line.replace(/^storage:\s*/, "").replace(/\s+#.*$/, "").trim().replace(/^["']|["']$/g, "");
  return raw.startsWith("~/") ? `${home}/${raw.slice(2)}` : raw;
}

/** Папка базы доски; null, если ключа нет. */
export function storageDir(configText, home) {
  const path = storageFile(configText, home);
  const cut = path?.lastIndexOf("/") ?? -1;
  return cut > 0 ? path.slice(0, cut) : null;
}

/**
 * Касается ли пачка путей `watchFolder` базы доски: сам файл, его `-wal`/`-shm`/`-journal`
 * или корень папки (watchFolder: «пачка с корнем — обнови всё»). Базы других досок в той же
 * папке — мимо.
 */
export function dbChanged(paths, file) {
  const dir = file.slice(0, file.lastIndexOf("/"));
  return paths.some((p) => p === file || p.startsWith(`${file}-`) || p === dir || p === `${dir}/`);
}

function idKey(id) {
  const m = /^(.*)-(\d+)$/.exec(id);
  return m ? [m[1], Number(m[2])] : [id, 0];
}

export function byId(a, b) {
  const [pa, na] = idKey(a.id);
  const [pb, nb] = idKey(b.id);
  return pa === pb ? na - nb : pa < pb ? -1 : 1;
}

/** Колонки в порядке COLUMNS; неизвестные статусы — в колонку `other`. */
export function columns(tasks) {
  const out = Object.fromEntries([...COLUMNS, "other"].map((c) => [c, []]));
  for (const t of tasks) (COLUMNS.includes(t.status) ? out[t.status] : out.other).push(t);
  for (const list of Object.values(out)) list.sort(byId);
  return out;
}

/** Статус агента как у mod `agents`: error → blocked. */
export function agentStatus(status) {
  return status === "error" ? "blocked" : status ?? null;
}

/**
 * Агенты карточек доски (D33): живые терминалы с метками `kanban.card` и `kanban.board`.
 * Map<card id, [{address, status, title}]>, самый срочный статус первым.
 */
export function agentsByCard(terminals, boardId) {
  const out = new Map();
  for (const t of terminals) {
    const labels = t.labels ?? {};
    if (t.state !== "live" || labels["kanban.board"] !== boardId || !labels["kanban.card"]) continue;
    const card = labels["kanban.card"];
    const agent = { address: t.address, status: agentStatus(t.status), title: t.title ?? t.address };
    out.set(card, [...(out.get(card) ?? []), agent]);
  }
  for (const list of out.values()) list.sort((a, b) => (RANK[b.status] ?? 0) - (RANK[a.status] ?? 0));
  return out;
}

/** Папка, где запускать агента карточки: repo карточки, иначе единственный repo, иначе папка доски. */
export function repoFolder(board, task) {
  const repos = board.repos ?? {};
  if (task.repo && repos[task.repo]) return repos[task.repo].path;
  const all = Object.values(repos);
  return all.length === 1 ? all[0].path : board.folder;
}

/** Аргументы `tab.new` для кнопки «Запустить». */
export function launchArgs(board, task) {
  return {
    name: task.id,
    space: board.space,
    folder: repoFolder(board, task),
    argv: ["claude"],
    task: `/task ${task.id}`,
    focus: true,
  };
}

/**
 * Переходы, которые mod предлагает по статусу (gui-2). `done` — из любого статуса,
 * его подтверждает второй клик (решение пользователя 2026-11-16, core-4 → divergence).
 */
export function transitions(status) {
  const by = {
    todo: ["take", "diverge"],
    in_progress: ["reset", "diverge"],
    to_merge: ["unready", "reset"],
  };
  return [...(by[status] ?? []), ...(status === "done" ? [] : ["done"])];
}

/** Значение поля доски в черновике: `null` у nullable — пустая строка для CLI (`''` → null). */
function fieldArg(value) {
  return value == null ? "" : String(value);
}

/**
 * Аргументы `kanban edit` из черновика: только изменённое. null — менять нечего.
 * draft: {title, note, fields: {name: value}}; fields — из `boards --json`.
 */
export function editArgs(task, draft, fields) {
  const args = [];
  if (draft.title.trim() && draft.title !== task.title) args.push("--title", draft.title);
  if (draft.note !== (task.note ?? "")) args.push("--note", draft.note);
  for (const f of fields ?? []) {
    if (!f.editable || !(f.name in (draft.fields ?? {}))) continue;
    const next = draft.fields[f.name];
    if ((next ?? null) !== (task[f.name] ?? null)) args.push("--field", `${f.name}=${fieldArg(next)}`);
  }
  return args.length ? ["edit", task.id, ...args] : null;
}

/** Короткий текст ошибки `exec` для шапки. */
export function execError(what, result) {
  const text = (result?.stderr || result?.stdout || "").trim().split("\n").slice(-1)[0];
  return `${what}: ${text || `exit ${result?.code}`}`;
}
