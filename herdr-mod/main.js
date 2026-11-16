// Доска kanban во вкладке herdr-app (D30, D33, D34): колонки по статусу, агент карточки по меткам
// терминала. Клик раскрывает карточку на месте; в ней правка (kanban edit), переходы, критерии,
// блокеры, «Открыть агента», «Запустить». Открыть: tab.new {mod: "kanban"}.

import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex, Input, InputState, Textarea, TextareaState } from "gpui-base";
import { checking, exec, home, panes, readTextFile, run, spaces, terminals, theme, watchFolder } from "herdr";

import {
  COLUMNS, agentsByCard, columns, editArgs, execError, hostSpaces, launchArgs, mergeBoards, storageDir, transitions,
} from "./board.js";

/** Резервный опрос: watchFolder могут отобрать (herdr.d.ts, watchFolder). */
const POLL_MS = 10_000;
const LABEL = { todo: "todo", in_progress: "in progress", to_merge: "to merge", divergence: "divergence", done: "done", other: "прочее" };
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
    this.error = null;
    this.selected = null;
    this.loaded = false;
    this.folders = [];
    this.edit = null;
    this.prompt = null;
    this.confirmDone = null;
    this.cardError = null;
    this.busy = false;
    this.handle = cx.focus_handle();
    if (checking()) return;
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
        await this.loadBoards();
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
      return;
    }
    const r = await exec("kanban", ["--board", b.board_id, "list", "--json"], { cwd: b.folder });
    if (r.code !== 0) throw new Error(execError("kanban list", r));
    this.tasks = JSON.parse(r.stdout);
  }

  /** Следит за папкой базы текущей доски; при смене доски — новая слежка. */
  ensureWatch(cx) {
    const b = this.board();
    if (!b || this.watched === b.board_id) return;
    this.watch?.cancel();
    this.watched = b.board_id;
    const id = b.board_id;
    cx.spawn(async (cx) => {
      const dir = storageDir(await readTextFile(b.config), home());
      if (!dir) return;
      while (this.watched === id) {
        this.watch = watchFolder(dir);
        await this.watch;
        if (this.watched !== id) return;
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

  select(id, cx) {
    this.selected = this.selected === id ? null : id;
    this.resetCardState();
    cx.notify();
  }

  switchBoard(id, cx) {
    this.current = id;
    this.selected = null;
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
    if (this.edit || this.prompt || this.confirmDone) {
      this.edit = null;
      this.prompt = null;
      this.confirmDone = null;
    } else {
      this.selected = null;
    }
    cx.stop_propagation();
    cx.notify();
  }

  agentMark(t, status) {
    if (status === "working") return svg("mods/workspace-chrome/spinner.svg").size(12).flex_none().text_color(t.working).spin(900);
    if (status === "blocked")
      return div().flex_none().px(6).h(18).rounded(5).bg(t.blocked + "26").text_size(10.5).font_semibold().text_color(t.blocked).flex().items_center().child("Needs you");
    if (status === "idle") return div().size(7).mx(2).flex_none().rounded(4).border(1.5).border_color(t.idle ?? t.dim);
    return div().size(7).mx(2).flex_none().rounded(4).bg(t[status] ?? t.dim);
  }

  button(t, id, text, kind, action) {
    const primary = kind === "primary";
    const danger = kind === "danger";
    return h_flex().id(id).h(26).px(10).items_center().rounded(7).border_1()
      .border_color(primary ? t.solid : danger ? t.blocked : t.input).bg(primary ? t.solid : danger ? t.blocked + "1f" : t.raised)
      .text_color(primary ? t.solid_foreground : danger ? t.blocked : t.foreground).text_size(11.5).font_medium()
      .when(this.busy, (el) => el.opacity(0.5))
      .when(!this.busy, (el) => el.cursor_pointer().hover((s) => s.opacity(0.88)).on_click((_e, cx) => action(cx)))
      .child(text);
  }

  chip(t, id, text, active, action) {
    return h_flex().id(id).h(22).px(8).items_center().rounded(6).cursor_pointer().text_size(11.5)
      .bg(active ? t.selected : t.raised).border_1().border_color(active ? t.accent : t.border).text_color(t.foreground)
      .on_click((_e, cx) => action(cx)).child(text);
  }

  section(t, title) {
    return div().pt(8).pb(2).text_size(10.5).text_color(t.dim).child(title);
  }

  /** Поля доски: в правке — выбор из choices или ввод; иначе — значения. */
  fieldsView(t, task) {
    const fields = (this.board()?.fields ?? []).filter((f) => f.name !== "repo" || task.repo);
    if (!fields.length) return null;
    const editing = this.edit?.id === task.id;
    return v_flex().gap(4).child(this.section(t, "Поля")).children(fields.map((f) => {
      const row = h_flex().id(`field-${f.name}`).gap(6).items_center().flex_wrap()
        .child(div().w(70).flex_none().text_size(11.5).text_color(t.muted).child(f.name));
      if (!editing || !f.editable) return row.child(div().text_size(12).text_color(t.foreground).child(task[f.name] == null || task[f.name] === "" ? "—" : String(task[f.name])));
      if (!f.choices) return row.child(Input.new(this.edit.text[f.name]).flex_1().h(26).px(8).rounded(6).border_1().border_color(t.input).bg(t.background).text_size(12));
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
        .child(Input.new(this.edit.title).h(28).px(8).rounded(6).border_1().border_color(t.accent).bg(t.background).text_size(12.5)))
      .child(this.section(t, "Note"))
      .when(editing, (el) => el.child(Textarea.new(this.edit.note).px(8).py(6).rounded(6).border_1().border_color(t.input).bg(t.background).text_size(12)))
      .when(!editing, (el) => el.child(div().text_size(12).text_color(task.note ? t.foreground : t.muted).child(task.note || "—")))
      .child(this.fieldsView(t, task) ?? div())
      .child(this.section(t, "Blocked by"))
      .child(h_flex().gap(4).flex_wrap().items_center()
        .children(blocked.map((label) => h_flex().id(`bl-${label}`).gap(4).h(22).px(8).items_center().rounded(6).bg(t.raised).text_size(11.5)
          .child(label)
          .child(div().id(`unbl-${label}`).cursor_pointer().text_color(t.muted).hover((s) => s.text_color(t.blocked))
            .on_click((_e, cx) => this.mutate(task.id, ["unblock", label, "--id", task.id], cx)).child("✕"))))
        .child(this.chip(t, `add-block-${task.id}`, "+ блокер", prompt?.kind === "block", (cx) => this.openPrompt(task, "block", cx))))
      .when((task.acceptance?.length ?? 0) > 0 || ["todo", "in_progress"].includes(task.status), (el) => el.child(this.section(t, "Acceptance"))
        .children((task.acceptance ?? []).map((a, i) => h_flex().id(`acc-${i}`).gap(6).items_start()
          .child(div().flex_none().text_size(12).text_color(a.state === "met" ? t.done : t.dim).child(a.state === "met" ? "✓" : "○"))
          .child(div().flex_1().min_w(0).text_size(12).text_color(t.foreground).child(a.text))))
        .when(["todo", "in_progress"].includes(task.status), (el) => el.child(h_flex().pt(2)
          .child(this.chip(t, `add-acc-${task.id}`, "+ критерий", prompt?.kind === "acceptance", (cx) => this.openPrompt(task, "acceptance", cx))))))
      .when(Boolean(prompt), (el) => el.child(h_flex().pt(6).gap(6).items_center()
        .child(Input.new(prompt.input).flex_1().h(28).px(8).rounded(6).border_1().border_color(t.accent).bg(t.background).text_size(12))
        .child(this.button(t, "prompt-ok", "OK", "primary", (cx) => this.submitPrompt(task, cx)))
        .child(this.button(t, "prompt-cancel", "Отмена", "plain", (cx) => { this.prompt = null; cx.notify(); }))))
      .child(this.section(t, "Agents"))
      .when(agents.length === 0, (el) => el.child(div().text_size(12).text_color(t.muted).child("Нет агента с этой карточкой")))
      .children(agents.map((a) => h_flex().gap(6).items_center().py(2)
        .child(this.agentMark(t, a.status))
        .child(div().flex_1().min_w(0).truncate().text_size(12).text_color(t.foreground).child(`${a.address} · ${a.title}`))
        .child(this.button(t, `focus-${a.address}`, "Открыть агента", "plain", () => run("agent.focus", { terminal: a.address })))))
      .when(Boolean(error), (el) => el.child(div().pt(6).text_size(11.5).text_color(t.blocked).child(`⚠ ${error}`)))
      .child(h_flex().pt(10).gap(6).flex_wrap().items_center()
        .when(editing, (el) => el
          .child(this.button(t, "save", "Сохранить", "primary", (cx) => this.save(task, cx)))
          .child(this.button(t, "cancel", "Отмена", "plain", (cx) => { this.edit = null; cx.notify(); })))
        .when(!editing, (el) => el
          .child(this.button(t, "edit", "Править", "plain", (cx) => this.startEdit(task, cx)))
          .children(transitions(task.status).map((op) => this.button(t, `move-${op}`,
            op === "done" && this.confirmDone === task.id ? "Точно done?" : MOVE[op], op === "done" ? "danger" : "plain", (cx) => this.move(task, op, cx))))
          .when(task.status === "todo" && Boolean(b), (el) => el
            .child(this.button(t, "launch", "Запустить", "primary", () => run("tab.new", launchArgs(b, task)))))));
  }

  card(t, task, agents) {
    const lead = agents[0];
    const open = task.acceptance?.filter((a) => a.state !== "met").length ?? 0;
    const total = task.acceptance?.length ?? 0;
    const expanded = this.selected === task.id;
    const head = v_flex().id(`head-${task.id}`).gap(4).cursor_pointer().on_click((_e, cx) => this.select(task.id, cx))
      .child(h_flex().gap(6).items_center()
        .child(div().flex_1().text_size(11).text_color(t.dim).child(task.id))
        .when(total > 0, (el) => el.child(div().text_size(10.5).text_color(t.dim).child(`${total - open}/${total}`)))
        .when(Boolean(lead), (el) => el.child(this.agentMark(t, lead.status))))
      .child(div().text_size(12.5).font_medium().text_color(t.foreground).child(task.title))
      .when(!expanded && task.blocked_by?.length > 0, (el) => el.child(div().text_size(10.5).text_color(t.muted).child(`⛔ ${task.blocked_by.join(", ")}`)));
    return v_flex().id(`card-${task.id}`).p(8).rounded(8).flex_none()
      .bg(t.surface).border_1().border_color(expanded ? t.accent : t.border)
      .when(!expanded, (el) => el.hover((s) => s.bg(t.hover)))
      .when(expanded, (el) => el.track_focus(this.handle).on_key_down((e, cx) => this.key(e, cx)))
      .child(head)
      .when(expanded, (el) => el.child(this.body(t, task, agents)));
  }

  column(t, key, tasks, agents) {
    return v_flex().id(`col-${key}`).flex_1().min_w(160).min_h(0).gap(6)
      .child(h_flex().gap(6).px(4).items_center()
        .child(div().text_size(12).font_semibold().text_color(t.foreground).child(LABEL[key]))
        .child(div().text_size(11).text_color(t.dim).child(String(tasks.length))))
      .child(v_flex().id(`list-${key}`).flex_1().min_h(0).gap(6).overflow_y_scrollbar()
        .children(tasks.map((task) => this.card(t, task, agents.get(task.id) ?? []))));
  }

  header(t) {
    const b = this.board();
    return v_flex().gap(6).px(14).pt(12).pb(8)
      .child(h_flex().gap(8).items_center()
        .child(div().text_size(14).font_semibold().text_color(t.foreground).child(b ? `Kanban · ${b.title ?? b.board_id}` : "Kanban"))
        .when(this.boards.length > 1, (el) => el.children(this.boards.map((x) =>
          this.chip(t, `board-${x.board_id}`, x.title ?? x.board_id, x.board_id === this.current, (cx) => this.switchBoard(x.board_id, cx))))))
      .when(Boolean(this.error), (el) => el.child(div().text_size(12).text_color(t.blocked).child(`⚠ ${this.error} — повтор через ${POLL_MS / 1000} с`)));
  }

  message(t, text) {
    return div().p(24).text_size(13).text_color(t.muted).child(text);
  }

  render(cx) {
    // В init своей панели ещё нет в panes(): доски грузятся, когда появилась (или сменилась) папка space.
    const key = hostSpaces(panes(), spaces()).map((h) => h.folder).join("\n");
    if (!checking() && key !== this.hostKey) {
      this.hostKey = key;
      if (key) this.refresh(cx);
    }
    const t = theme();
    const root = v_flex().id("kanban").size_full().min_h(0).bg(t.canvas).text_color(t.foreground).child(this.header(t));
    if (!this.loaded) return root.child(this.message(t, "Загрузка доски…"));
    const b = this.board();
    if (!b) {
      if (this.error) return root;
      const where = this.folders.length ? this.folders.join(", ") : "папки space";
      return root.child(this.message(t, `Для ${where} нет доски kanban (kanban boards пуст).`));
    }
    const cols = columns(this.tasks);
    const agents = agentsByCard(terminals(), b.board_id);
    const keys = cols.other.length ? [...COLUMNS, "other"] : COLUMNS;
    return root.child(h_flex().id("columns").flex_1().min_h(0).items_stretch().gap(10).px(14).pb(14)
      .children(keys.map((k) => this.column(t, k, cols[k], agents))));
  }
}
