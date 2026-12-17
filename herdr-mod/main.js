// Доска kanban во вкладке herdr-app (D30, D33, D34): колонки по статусу, агент карточки по меткам
// терминала. Клик открывает карточку в модалке — копии этого mod в оверлее (`openOverlay`,
// props {card, board}); в ней правка (kanban edit), переходы, критерии, блокеры, «Открыть агента»,
// «Запустить». Открыть доску: tab.new {mod: "kanban"}.

import { View, div, list, svg } from "gpui-kit";
import { v_flex, h_flex, Input, InputState, Scrollbar, Textarea, TextareaState } from "gpui-base";
import {
  checking, closeOverlay, exec, home, openOverlay, panes, props, readTextFile, run, spaces, terminals, theme, watchFolder,
} from "herdr";

import {
  COLUMNS, DEFAULT_SORT, MERGE_TRAIN, NO_EPIC, agentsByCard, columns, dbChanged, editArgs, epicOptions, execError, filterTasks, formatDate,
  hostSpaces, launchArgs, mergeBoards, mergeTrainArgs, multiRepo, nextSort, sortModes, sortTasks, storageDir, storageFile, toggle, transitions,
} from "./board.js";

/** Резервный опрос: watchFolder могут отобрать (herdr.d.ts, watchFolder). */
const POLL_MS = 10_000;
/** Форма paper-md (viewer.css): радиус, жёсткая тень, шрифты из ~/.config/paper-md. Цвета — тема herdr. */
const RADIUS = 2;
/** Множитель всех размеров текста доски и модалки. */
const FONT_SCALE = 1.2;
const fs = (px) => Math.round(px * FONT_SCALE * 2) / 2;
const STROKE = 1.5;
const FONT_UI = "Anka/Coder";
const FONT_TEXT = "Annotation Mono Comic Cyrillic";
/** Модалка карточки: ширина в px, высота — доля окна (OverlaySpec). */
const MODAL = { width: 760, height: 0.85 };
const LABEL = { todo: "todo", in_progress: "in progress", to_merge: "to merge", divergence: "divergence", done: "done", other: "прочее" };
const SORT_LABEL = { domain: "домен", repo: "repo", created: "созд", updated: "изм", severity: "sev" };
/** Полоса severity слева на карточке; LOW и пусто — без полосы. */
const STRIPE = 4;
const severityColor = (t, value) => ({ HIGH: t.blocked, MEDIUM: t.ansi3 })[value] ?? null;
const MOVE = { take: "Взять", reset: "В todo", unready: "Вернуть в работу", diverge: "Divergence…", done: "Done" };
const PROMPT = {
  diverge: { placeholder: "Причина (note для divergence)", args: (id, v) => ["diverge", id, "--note", v] },
  acceptance: { placeholder: "Новый критерий готовности", args: (id, v) => ["acceptance-add", id, "--text", v] },
  block: { placeholder: "Блокер: id карточки или epic:<name>", args: (id, v) => ["block", id, "--by", v] },
};

export default class Kanban extends View {
  init(_props, cx) {
    this.boards = [];
    this.current = null;
    this.tasks = [];
    this.cols = columns([]);
    this.error = null;
    this.loaded = false;
    this.folders = [];
    this.edit = null;
    this.prompt = null;
    this.confirmDone = null;
    this.cardError = null;
    this.busy = false;
    /** Сортировка по колонке: {key, dir}; нет записи — DEFAULT_SORT. */
    this.sorts = {};
    /** Первый клик по merge-train ждёт второго (подтверждение запуска). */
    this.confirmTrain = false;
    /** Фильтр доски: выбранные эпики (ИЛИ) и строка поиска. Сбрасывается при смене доски. */
    this.epics = [];
    this.query = "";
    /** Очередь to_merge без фильтра: merge-train вливает её всю. */
    this.queue = 0;
    this.handle = cx.focus_handle();
    // Копия в оверлее: одна карточка доски, доску передал открывший (props {card, board}).
    const p = checking() ? null : props();
    this.modal = p?.overlay && p.card && p.board ? { overlay: p.overlay, card: p.card } : null;
    if (this.modal) {
      this.boards = [p.board];
      this.current = p.board.board_id;
      this.folders = [p.board.folder];
    }
    if (checking()) return;
    if (!this.modal) {
      this.search = InputState.new({ placeholder: "Поиск: id, заголовок, note" });
      this.search.on("change", (_e, cx) => {
        this.query = this.search.value();
        this.applyFilter();
        cx.notify();
      });
    }
    this.refresh(cx);
    cx.timer.every(POLL_MS, (cx) => this.refresh(cx));
  }

  async close() {
    this.watch?.cancel();
  }

  board() {
    return this.boards.find((b) => b.board_id === this.current) ?? null;
  }

  refresh(cx) {
    cx.spawn(async (cx) => {
      try {
        if (!this.modal) await this.loadBoards();
        await this.loadTasks();
        this.error = null;
      } catch (e) {
        this.error = e instanceof Error ? e.message : String(e);
      }
      if (this.folders.length || this.error) this.loaded = true;
      this.ensureWatch(cx);
      cx.notify();
    });
  }

  async loadBoards() {
    const hosts = hostSpaces(panes(), spaces());
    this.folders = hosts.map((h) => h.folder || home());
    const lists = [];
    for (const h of hosts) {
      const r = await exec("kanban", ["boards", "--json"], { cwd: h.folder || home() });
      if (r.code !== 0) throw new Error(execError("kanban boards", r));
      lists.push({ space: h.id, boards: JSON.parse(r.stdout) });
    }
    this.boards = mergeBoards(lists);
    if (!this.board()) this.current = this.boards[0]?.board_id ?? null;
  }

  async loadTasks() {
    const b = this.board();
    if (!b) {
      this.tasks = [];
      this.applyFilter();
      return;
    }
    const r = await exec("kanban", ["--board", b.board_id, "list", "--json"], { cwd: b.folder });
    if (r.code !== 0) throw new Error(execError("kanban list", r));
    this.tasks = JSON.parse(r.stdout);
    this.applyFilter();
  }

  /** Колонки из карточек, прошедших фильтр доски. */
  applyFilter() {
    this.cols = columns(filterTasks(this.tasks, { query: this.query, epics: this.epics }));
    this.queue = this.tasks.filter((t) => t.status === "to_merge").length;
  }

  /** Следит за папкой базы текущей доски; при смене доски — новая слежка. */
  ensureWatch(cx) {
    const b = this.board();
    if (!b || this.watched === b.board_id) return;
    this.watch?.cancel();
    this.watched = b.board_id;
    const id = b.board_id;
    cx.spawn(async (cx) => {
      const config = await readTextFile(b.config);
      const dir = storageDir(config, home());
      const file = storageFile(config, home());
      if (!dir || !file) return;
      while (this.watched === id) {
        this.watch = watchFolder(dir);
        const paths = await this.watch;
        if (this.watched !== id) return;
        // В папке базы лежат базы и других досок: их записи не перегружают эту.
        if (!dbChanged(paths, file)) continue;
        try {
          await this.loadTasks();
          this.error = null;
        } catch (e) {
          this.error = e instanceof Error ? e.message : String(e);
        }
        cx.notify();
      }
    });
  }

  /** Мутация через CLI (доску правит только kanban). Ошибка — в раскрытой карточке. */
  mutate(id, args, cx, onDone) {
    const b = this.board();
    if (!b || this.busy) return;
    this.busy = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await exec("kanban", ["--board", b.board_id, ...args], { cwd: b.folder });
        this.cardError = r.code === 0 ? null : { id, text: execError(`kanban ${args[0]}`, r) };
        if (r.code === 0) {
          onDone?.();
          await this.loadTasks();
        }
      } catch (e) {
        this.cardError = { id, text: e instanceof Error ? e.message : String(e) };
      }
      this.busy = false;
      cx.notify();
    });
  }

  resetCardState() {
    this.edit = null;
    this.prompt = null;
    this.confirmDone = null;
    this.cardError = null;
  }

  /** Открывает карточку в модалке поверх окна; Esc и клик мимо закрывают её. */
  openCard(id) {
    const b = this.board();
    if (!b) return;
    openOverlay({ mod: "kanban", kind: "dialog", width: MODAL.width, height: MODAL.height, props: { card: id, board: b } });
  }

  closeModal() {
    if (this.modal) closeOverlay(this.modal.overlay);
  }

  switchBoard(id, cx) {
    this.current = id;
    this.confirmTrain = false;
    this.epics = [];
    this.query = "";
    this.search?.set_value("");
    this.resetCardState();
    this.refresh(cx);
  }

  startEdit(task, cx) {
    const b = this.board();
    const fields = Object.fromEntries((b?.fields ?? []).filter((f) => f.editable).map((f) => [f.name, task[f.name] ?? null]));
    const note = TextareaState.new({ value: task.note ?? "", rows: 4 });
    note.set_auto_grow(3, 14);
    const title = InputState.new({ value: task.title });
    this.edit = { id: task.id, title, note, fields, text: {} };
    for (const f of b?.fields ?? []) {
      if (f.editable && !f.choices) this.edit.text[f.name] = InputState.new({ value: fields[f.name] == null ? "" : String(fields[f.name]) });
    }
    this.prompt = null;
    this.cardError = null;
    title.focus();
    cx.notify();
  }

  save(task, cx) {
    const e = this.edit;
    const fields = { ...e.fields };
    for (const [name, input] of Object.entries(e.text)) fields[name] = input.value() === "" ? null : input.value();
    const args = editArgs(task, { title: e.title.value(), note: e.note.value(), fields }, this.board()?.fields);
    if (!args) {
      this.edit = null;
      cx.notify();
      return;
    }
    this.mutate(task.id, args, cx, () => (this.edit = null));
  }

  openPrompt(task, kind, cx) {
    const input = InputState.new({ placeholder: PROMPT[kind].placeholder });
    input.on("submit", (_e, cx) => this.submitPrompt(task, cx));
    this.prompt = { id: task.id, kind, input };
    this.edit = null;
    this.confirmDone = null;
    input.focus();
    cx.notify();
  }

  submitPrompt(task, cx) {
    const p = this.prompt;
    const value = p?.input.value().trim();
    if (!value) return;
    this.mutate(task.id, PROMPT[p.kind].args(task.id, value), cx, () => (this.prompt = null));
  }

  move(task, op, cx) {
    if (op === "diverge") return this.openPrompt(task, "diverge", cx);
    if (op === "done" && this.confirmDone !== task.id) {
      this.confirmDone = task.id;
      cx.notify();
      return;
    }
    this.confirmDone = null;
    this.mutate(task.id, [op, task.id], cx);
  }

  key(e, cx) {
    if (e.key !== "escape") return;
    if (!(this.edit || this.prompt || this.confirmDone)) return this.closeModal();
    this.edit = null;
    this.prompt = null;
    this.confirmDone = null;
    cx.stop_propagation();
    cx.notify();
  }

  agentMark(t, status) {
    if (status === "working") return svg("mods/workspace-chrome/spinner.svg").size(12).flex_none().text_color(t.working).spin(900);
    if (status === "blocked")
      return div().flex_none().px(6).h(18).rounded(5).bg(t.blocked + "26").text_size(fs(10.5)).font_semibold().text_color(t.blocked).flex().items_center().child("Needs you");
    if (status === "idle") return div().size(7).mx(2).flex_none().rounded(4).border(1.5).border_color(t.idle ?? t.dim);
    return div().size(7).mx(2).flex_none().rounded(4).bg(t[status] ?? t.dim);
  }

  /** Кнопка paper: рамка чернилами, верхний регистр; primary — чернила на бумаге наоборот. */
  button(t, id, text, kind, action) {
    const primary = kind === "primary";
    const danger = kind === "danger";
    const ink = primary ? t.solid : danger ? t.blocked : t.foreground;
    return h_flex().id(id).h(24).px(10).items_center().rounded(RADIUS).border(STROKE).border_color(ink)
      .bg(primary ? t.solid : danger ? t.blocked + "14" : t.raised)
      .text_color(primary ? t.solid_foreground : danger ? t.blocked : t.muted).text_size(fs(11))
      .when(this.busy, (el) => el.opacity(0.5))
      .when(!this.busy, (el) => el.cursor_pointer()
        .hover((s) => (primary ? s.opacity(0.88) : s.bg(t.hover).text_color(danger ? t.blocked : t.foreground)))
        .on_click((_e, cx) => action(cx)))
      .child(text.toUpperCase());
  }

  chip(t, id, text, active, action) {
    return h_flex().id(id).h(22).px(8).items_center().rounded(RADIUS).cursor_pointer().text_size(fs(11))
      .bg(active ? t.selected : t.raised).border(STROKE).border_color(active ? t.accent : t.border)
      .text_color(active ? t.foreground : t.muted).hover((s) => s.border_color(t.foreground).text_color(t.foreground))
      .on_click((_e, cx) => action(cx)).child(text);
  }

  /** Подпись раздела paper (`.label`): мелко, верхний регистр, тускло. */
  section(t, title) {
    return div().pt(10).pb(3).text_size(fs(9.5)).text_color(t.dim).child(title.toUpperCase());
  }

  input(t, el, focused = false) {
    return el.rounded(RADIUS).border(STROKE).border_color(focused ? t.accent : t.foreground).bg(t.background).font_family(FONT_TEXT);
  }

  /** Поля доски: в правке — выбор из choices или ввод; иначе — значения. */
  fieldsView(t, task) {
    const fields = (this.board()?.fields ?? []).filter((f) => f.name !== "repo" || task.repo);
    if (!fields.length) return null;
    const editing = this.edit?.id === task.id;
    return v_flex().gap(4).child(this.section(t, "Поля")).children(fields.map((f) => {
      const row = h_flex().id(`field-${f.name}`).gap(6).items_center().flex_wrap()
        .child(div().w(70).flex_none().text_size(fs(11)).text_color(t.muted).child(f.name));
      if (!editing || !f.editable) return row.child(div().text_size(fs(12)).text_color(t.foreground).child(task[f.name] == null || task[f.name] === "" ? "—" : String(task[f.name])));
      if (!f.choices) return row.child(this.input(t, Input.new(this.edit.text[f.name]).flex_1().h(26).px(8).text_size(fs(12))));
      const options = [...(f.nullable ? [null] : []), ...f.choices];
      return row.children(options.map((v) => this.chip(t, `f-${f.name}-${v ?? "null"}`, v == null ? "—" : v === "" ? "«»" : v, (this.edit.fields[f.name] ?? null) === v, (cx) => {
        this.edit.fields[f.name] = v;
        cx.notify();
      })));
    }));
  }

  body(t, task, agents) {
    const b = this.board();
    const editing = this.edit?.id === task.id;
    const prompt = this.prompt?.id === task.id ? this.prompt : null;
    const error = this.cardError?.id === task.id ? this.cardError.text : null;
    const blocked = task.blocked_by ?? [];
    return v_flex().gap(2).pt(4)
      .when(editing, (el) => el.child(this.section(t, "Title"))
        .child(this.input(t, Input.new(this.edit.title).h(28).px(8).text_size(fs(12.5)), true)))
      .child(this.section(t, "Note"))
      .when(editing, (el) => el.child(this.input(t, Textarea.new(this.edit.note).px(8).py(6).text_size(fs(12)))))
      .when(!editing, (el) => el.child(div().font_family(FONT_TEXT).text_size(fs(12)).line_height(1.5).text_color(task.note ? t.foreground : t.muted).child(task.note || "—")))
      .child(this.fieldsView(t, task) ?? div())
      .child(this.section(t, "Blocked by"))
      .child(h_flex().gap(4).flex_wrap().items_center()
        .children(blocked.map((label) => h_flex().id(`bl-${label}`).gap(4).h(22).px(8).items_center().rounded(RADIUS).border(STROKE).border_color(t.border).bg(t.raised).text_size(fs(11))
          .child(label)
          .child(div().id(`unbl-${label}`).cursor_pointer().text_color(t.muted).hover((s) => s.text_color(t.blocked))
            .on_click((_e, cx) => this.mutate(task.id, ["unblock", label, "--id", task.id], cx)).child("✕"))))
        .child(this.chip(t, `add-block-${task.id}`, "+ блокер", prompt?.kind === "block", (cx) => this.openPrompt(task, "block", cx))))
      .when((task.acceptance?.length ?? 0) > 0 || ["todo", "in_progress"].includes(task.status), (el) => el.child(this.section(t, "Acceptance"))
        .children((task.acceptance ?? []).map((a, i) => h_flex().id(`acc-${i}`).gap(6).items_start()
          .child(div().flex_none().text_size(fs(12)).text_color(a.state === "met" ? t.done : t.dim).child(a.state === "met" ? "✓" : "○"))
          .child(div().flex_1().min_w(0).font_family(FONT_TEXT).text_size(fs(12)).text_color(t.foreground).child(a.text))))
        .when(["todo", "in_progress"].includes(task.status), (el) => el.child(h_flex().pt(2)
          .child(this.chip(t, `add-acc-${task.id}`, "+ критерий", prompt?.kind === "acceptance", (cx) => this.openPrompt(task, "acceptance", cx))))))
      .when(Boolean(prompt), (el) => el.child(h_flex().pt(6).gap(6).items_center()
        .child(this.input(t, Input.new(prompt.input).flex_1().h(28).px(8).text_size(fs(12)), true))
        .child(this.button(t, "prompt-ok", "OK", "primary", (cx) => this.submitPrompt(task, cx)))
        .child(this.button(t, "prompt-cancel", "Отмена", "plain", (cx) => { this.prompt = null; cx.notify(); }))))
      .child(this.section(t, "Agents"))
      .when(agents.length === 0, (el) => el.child(div().text_size(fs(12)).text_color(t.muted).child("Нет агента с этой карточкой")))
      .children(agents.map((a) => h_flex().gap(6).items_center().py(2)
        .child(this.agentMark(t, a.status))
        .child(div().flex_1().min_w(0).truncate().text_size(fs(12)).text_color(t.foreground).child(`${a.address} · ${a.title}`))
        .child(this.button(t, `focus-${a.address}`, "Открыть агента", "plain", () => { run("agent.focus", { terminal: a.address }); this.closeModal(); }))))
      .when(Boolean(error), (el) => el.child(div().pt(6).text_size(fs(11.5)).text_color(t.blocked).child(`⚠ ${error}`)))
      .child(h_flex().pt(10).gap(6).flex_wrap().items_center()
        .when(editing, (el) => el
          .child(this.button(t, "save", "Сохранить", "primary", (cx) => this.save(task, cx)))
          .child(this.button(t, "cancel", "Отмена", "plain", (cx) => { this.edit = null; cx.notify(); })))
        .when(!editing, (el) => el
          .child(this.button(t, "edit", "Править", "plain", (cx) => this.startEdit(task, cx)))
          .children(transitions(task.status).map((op) => this.button(t, `move-${op}`,
            op === "done" && this.confirmDone === task.id ? "Точно done?" : MOVE[op], op === "done" ? "danger" : "plain", (cx) => this.move(task, op, cx))))
          .when(task.status === "todo" && Boolean(b), (el) => el
            .child(this.button(t, "launch", "Запустить", "primary", () => { run("tab.new", launchArgs(b, task)); this.closeModal(); })))));
  }

  /** Шапка карточки: id, критерии, агент, заголовок, блокеры. Без обработчиков — её рисует и строка list. */
  cardHead(t, task, agents, expanded, titleSize = 12.5) {
    const lead = agents[0];
    const open = task.acceptance?.filter((a) => a.state !== "met").length ?? 0;
    const total = task.acceptance?.length ?? 0;
    const meta = [task.epic, multiRepo(this.board()) ? task.repo : null, formatDate(task.created_at)].filter(Boolean).join(" · ");
    return v_flex().gap(4)
      .child(h_flex().gap(6).items_center()
        .child(div().flex_1().text_size(fs(10.5)).text_color(t.dim).child(task.id))
        .when(total > 0, (el) => el.child(div().text_size(fs(10.5)).text_color(open ? t.dim : t.done).child(`${total - open}/${total}`)))
        .when(Boolean(lead), (el) => el.child(this.agentMark(t, lead.status))))
      .child(div().font_family(FONT_TEXT).text_size(titleSize).line_height(1.4).text_color(t.foreground).child(task.title))
      .when(!expanded && task.blocked_by?.length > 0, (el) => el.child(div().text_size(fs(10.5)).text_color(t.muted).child(`⛔ ${task.blocked_by.join(", ")}`)))
      .when(Boolean(meta), (el) => el.child(div().text_size(fs(10)).text_color(t.dim).child(meta)));
  }

  /** Свёрнутая карточка — строка виртуального списка: без обработчиков и состояния (gpui-kit `list`). */
  row(t, task, agents) {
    const stripe = severityColor(t, task.severity);
    return div().pb(8).pr(2)
      .child(h_flex().items_stretch().overflow_hidden().rounded(RADIUS).cursor_pointer().bg(t.surface).border(STROKE).border_color(t.border)
        .hover((s) => s.border_color(t.foreground))
        .when(Boolean(stripe), (el) => el.child(div().w(STRIPE).flex_none().self_stretch().bg(stripe)))
        .child(v_flex().flex_1().min_w(0).p(8).child(this.cardHead(t, task, agents, false))));
  }

  /** Модалка: карточка целиком, со скроллом; оверлей задаёт размер, так что высота определена. */
  modalView(t) {
    const root = v_flex().id("kanban-card").size_full().min_h(0).bg(t.surface).font_family(FONT_UI).text_color(t.foreground)
      .track_focus(this.handle).on_key_down((e, cx) => this.key(e, cx));
    const task = this.tasks.find((x) => x.id === this.modal.card);
    const b = this.board();
    if (!task || !b) {
      const text = this.error ? `⚠ ${this.error}` : this.loaded ? `Карточки ${this.modal.card} нет на доске.` : "Загрузка карточки…";
      return root.child(this.message(t, text));
    }
    const agents = agentsByCard(terminals(), b.board_id).get(task.id) ?? [];
    return root
      .child(h_flex().gap(8).px(18).pt(14).pb(10).items_start().border_b(STROKE).border_color(t.foreground)
        .child(div().flex_1().min_w(0).child(this.cardHead(t, task, agents, true, 15)))
        .child(div().id("modal-close").flex_none().px(4).cursor_pointer().text_size(fs(14)).text_color(t.muted)
          .hover((s) => s.text_color(t.foreground)).on_click(() => this.closeModal()).child("✕")))
      .child(v_flex().id("modal-body").flex_1().min_h(0).px(18).pb(16).overflow_y_scrollbar()
        .child(this.body(t, task, agents)));
  }

  /** Сортировка колонки; режим, которого нет у текущей доски (repo после смены доски), — DEFAULT_SORT. */
  sortOf(col) {
    const sort = this.sorts[col];
    return sort && sortModes(this.board()).includes(sort.key) ? sort : DEFAULT_SORT;
  }

  /** Режимы сортировки колонки: клик по активному меняет направление. */
  sortBar(t, col) {
    const sort = this.sortOf(col);
    return h_flex().gap(8).px(2).pb(6).flex_wrap().children(sortModes(this.board()).map((key) => {
      const active = sort.key === key;
      return div().id(`sort-${col}-${key}`).cursor_pointer().text_size(fs(10)).text_color(active ? t.foreground : t.dim)
        .when(active, (el) => el.underline())
        .hover((s) => s.text_color(t.foreground))
        .on_click((_e, cx) => {
          this.sorts = { ...this.sorts, [col]: nextSort(sort, key) };
          cx.notify();
        })
        .child(active ? `${SORT_LABEL[key]} ${sort.dir === "asc" ? "↑" : "↓"}` : SORT_LABEL[key]);
    }));
  }

  /** Клик по merge-train: первый — подтверждение, второй — вкладка с агентом. Пустая очередь — ничего. */
  clickTrain(queued, cx) {
    const b = this.board();
    if (!b || queued === 0) return;
    if (!this.confirmTrain) {
      this.confirmTrain = true;
      cx.notify();
      return;
    }
    this.confirmTrain = false;
    run("tab.new", mergeTrainArgs(b));
    cx.notify();
  }

  /** Псевдо-карточка merge-train: строка списка без обработчиков, как `row`. */
  trainRow(t, queued) {
    const ready = queued > 0;
    const text = !ready ? "очередь пуста" : this.confirmTrain ? "Точно запустить?" : `Запустить · ${queued} в очереди`;
    return div().pb(8).pr(2)
      .child(v_flex().gap(4).p(8).rounded(RADIUS).bg(t.raised).border(STROKE)
        .border_color(this.confirmTrain && ready ? t.blocked : ready ? t.foreground : t.border)
        .when(ready, (el) => el.cursor_pointer().hover((s) => s.bg(t.hover)))
        .when(!ready, (el) => el.opacity(0.6))
        .child(div().text_size(fs(10.5)).text_color(t.dim).child("MERGE-TRAIN"))
        .child(div().text_size(fs(12)).text_color(this.confirmTrain && ready ? t.blocked : ready ? t.foreground : t.muted).child(text)));
  }

  column(t, key, all, agents) {
    const sorted = sortTasks(all, this.sortOf(key));
    const train = key === "to_merge";
    const tasks = train ? [{ id: MERGE_TRAIN }, ...sorted] : sorted;
    return v_flex().id(`col-${key}`).flex_1().min_w(170).min_h(0)
      .child(h_flex().gap(6).px(2).pb(6).items_center()
        .child(div().text_size(fs(11)).text_color(t.foreground).child(LABEL[key].toUpperCase()))
        .child(div().flex_1())
        .child(div().text_size(fs(10.5)).text_color(t.dim).child(String(sorted.length))))
      .child(div().mb(8).border_b(STROKE).border_color(t.foreground).child(this.sortBar(t, key)))
      .child(v_flex().relative().flex_1().min_h(0)
        .child(list(`list-${key}`, tasks.length, (i) => tasks[i].id,
          (i) => (tasks[i].id === MERGE_TRAIN ? this.trainRow(t, this.queue) : this.row(t, tasks[i], agents.get(tasks[i].id) ?? [])))
          .size_full()
          .on_item_click((id, cx) => (id === MERGE_TRAIN ? this.clickTrain(this.queue, cx) : this.openCard(id))))
        .child(Scrollbar.vertical(`list-${key}`).absolute().inset_0()));
  }

  /** Фильтр доски: поиск и чипы эпиков; чипы — только у доски с полем `epic`. */
  filterBar(t, b) {
    const epics = epicOptions(b, this.tasks);
    const options = epics.length ? [...epics, NO_EPIC] : [];
    return h_flex().gap(6).items_center().flex_wrap()
      .child(this.input(t, Input.new(this.search).w(280).h(26).px(8).text_size(fs(12))))
      .children(options.map((v) => this.chip(t, `epic-${v || "none"}`, v || "без эпика", this.epics.includes(v), (cx) => {
        this.epics = toggle(this.epics, v);
        this.applyFilter();
        cx.notify();
      })));
  }

  header(t) {
    const b = this.board();
    return v_flex().gap(6).px(14).pt(12).pb(12)
      .child(h_flex().gap(8).items_center()
        .child(div().text_size(fs(13)).text_color(t.foreground).child(b ? `KANBAN · ${(b.title ?? b.board_id).toUpperCase()}` : "KANBAN"))
        .when(this.boards.length > 1, (el) => el.children(this.boards.map((x) =>
          this.chip(t, `board-${x.board_id}`, x.title ?? x.board_id, x.board_id === this.current, (cx) => this.switchBoard(x.board_id, cx))))))
      .when(Boolean(b && this.search), (el) => el.child(this.filterBar(t, b)))
      .when(Boolean(this.error), (el) => el.child(div().text_size(fs(12)).text_color(t.blocked).child(`⚠ ${this.error} — повтор через ${POLL_MS / 1000} с`)));
  }

  message(t, text) {
    return div().p(24).text_size(fs(13)).text_color(t.muted).child(text);
  }

  render(cx) {
    if (this.modal) return this.modalView(theme());
    // В init своей панели ещё нет в panes(): доски грузятся, когда появилась (или сменилась) папка space.
    const key = hostSpaces(panes(), spaces()).map((h) => h.folder).join("\n");
    if (!checking() && key !== this.hostKey) {
      this.hostKey = key;
      if (key) this.refresh(cx);
    }
    const t = theme();
    const root = v_flex().id("kanban").size_full().min_h(0).bg(t.canvas).font_family(FONT_UI).text_color(t.foreground).child(this.header(t));
    if (!this.loaded) return root.child(this.message(t, "Загрузка доски…"));
    const b = this.board();
    if (!b) {
      if (this.error) return root;
      const where = this.folders.length ? this.folders.join(", ") : "папки space";
      return root.child(this.message(t, `Для ${where} нет доски kanban (kanban boards пуст).`));
    }
    const cols = this.cols;
    const agents = agentsByCard(terminals(), b.board_id);
    const keys = cols.other.length ? [...COLUMNS, "other"] : COLUMNS;
    return root.child(h_flex().id("columns").flex_1().min_h(0).items_stretch().gap(14).px(14).pb(10)
      .children(keys.map((k) => this.column(t, k, cols[k], agents))));
  }
}
