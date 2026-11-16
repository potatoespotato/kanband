// Доска kanban во вкладке herdr-app (D30, D33, D34): колонки по статусу, агент карточки по меткам
// терминала, «Открыть агента» и «Запустить». Открыть: tab.new {mod: "kanban"}.

import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { checking, exec, home, panes, readTextFile, run, spaces, terminals, theme, watchFolder } from "herdr";

import { COLUMNS, agentsByCard, columns, execError, hostSpaces, launchArgs, mergeBoards, storageDir } from "./board.js";

/** Резервный опрос: watchFolder могут отобрать (herdr.d.ts, watchFolder). */
const POLL_MS = 10_000;
const LABEL = { todo: "todo", in_progress: "in progress", to_merge: "to merge", divergence: "divergence", done: "done", other: "прочее" };

export default class Kanban extends View {
  init(_props, cx) {
    this.boards = [];
    this.current = null;
    this.tasks = [];
    this.error = null;
    this.selected = null;
    this.loaded = false;
    this.folders = [];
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

  select(id, cx) {
    this.selected = this.selected === id ? null : id;
    cx.notify();
  }

  switchBoard(id, cx) {
    this.current = id;
    this.selected = null;
    this.refresh(cx);
  }

  agentMark(t, status) {
    if (status === "working") return svg("mods/workspace-chrome/spinner.svg").size(12).flex_none().text_color(t.working).spin(900);
    if (status === "blocked")
      return div().flex_none().px(6).h(18).rounded(5).bg(t.blocked + "26").text_size(10.5).font_semibold().text_color(t.blocked).flex().items_center().child("Needs you");
    if (status === "idle") return div().size(7).mx(2).flex_none().rounded(4).border(1.5).border_color(t.idle ?? t.dim);
    return div().size(7).mx(2).flex_none().rounded(4).bg(t[status] ?? t.dim);
  }

  button(t, id, text, primary, action) {
    return h_flex().id(id).h(28).px(12).items_center().rounded(7).border_1()
      .border_color(primary ? t.solid : t.input).bg(primary ? t.solid : t.raised)
      .text_color(primary ? t.solid_foreground : t.foreground).text_size(12).font_medium().cursor_pointer()
      .hover((s) => s.opacity(0.88)).on_click(action).child(text);
  }

  card(t, task, agents) {
    const lead = agents[0];
    const open = task.acceptance?.filter((a) => a.state !== "met").length ?? 0;
    const total = task.acceptance?.length ?? 0;
    return v_flex().id(`card-${task.id}`).gap(4).p(8).rounded(8).cursor_pointer()
      .bg(t.surface).border_1().border_color(this.selected === task.id ? t.accent : t.border)
      .hover((s) => s.bg(t.hover)).on_click((_e, cx) => this.select(task.id, cx))
      .child(h_flex().gap(6).items_center()
        .child(div().flex_1().text_size(11).text_color(t.dim).child(task.id))
        .when(total > 0, (el) => el.child(div().text_size(10.5).text_color(t.dim).child(`${total - open}/${total}`)))
        .when(Boolean(lead), (el) => el.child(this.agentMark(t, lead.status))))
      .child(div().text_size(12.5).text_color(t.foreground).child(task.title))
      .when(task.blocked_by?.length > 0, (el) => el.child(div().text_size(10.5).text_color(t.muted).child(`⛔ ${task.blocked_by.join(", ")}`)));
  }

  column(t, key, tasks, agents) {
    return v_flex().id(`col-${key}`).flex_1().min_w(160).min_h(0).gap(6)
      .child(h_flex().gap(6).px(4).items_center()
        .child(div().text_size(12).font_semibold().text_color(t.foreground).child(LABEL[key]))
        .child(div().text_size(11).text_color(t.dim).child(String(tasks.length))))
      .child(v_flex().id(`list-${key}`).flex_1().min_h(0).gap(6).overflow_y_scrollbar()
        .children(tasks.map((task) => this.card(t, task, agents.get(task.id) ?? []))));
  }

  details(t, task, agents) {
    const b = this.board();
    const section = (title) => div().pt(10).pb(4).text_size(11).text_color(t.dim).child(title);
    const blocked = task.blocked_by?.length > 0;
    return v_flex().id("details").w(380).flex_none().min_h(0).p(14).gap(2).overflow_y_scrollbar()
      .bg(t.surface).border_l_1().border_color(t.border)
      .child(h_flex().items_center().gap(8)
        .child(div().flex_1().text_size(12).text_color(t.dim).child(`${task.id} · ${task.status}`))
        .child(div().id("details-close").cursor_pointer().text_color(t.muted).on_click((_e, cx) => this.select(task.id, cx)).child("✕")))
      .child(div().pt(4).text_size(15).font_semibold().text_color(t.foreground).child(task.title))
      .when(Boolean(task.note), (el) => el.child(section("Note")).child(div().text_size(12.5).text_color(t.foreground).child(task.note)))
      .when(blocked, (el) => el.child(section("Blocked by")).child(div().text_size(12.5).text_color(t.foreground).child(task.blocked_by.join(", "))))
      .when(task.acceptance?.length > 0, (el) => el.child(section("Acceptance")).children(task.acceptance.map((a, i) =>
        h_flex().id(`acc-${i}`).gap(6).items_start()
          .child(div().flex_none().text_size(12).text_color(a.state === "met" ? t.done : t.dim).child(a.state === "met" ? "✓" : "○"))
          .child(div().flex_1().min_w(0).text_size(12).text_color(t.foreground).child(a.text)))))
      .child(section("Agents"))
      .when(agents.length === 0, (el) => el.child(div().text_size(12).text_color(t.muted).child("Нет агента с этой карточкой")))
      .children(agents.map((a) => h_flex().gap(8).items_center().py(3)
        .child(this.agentMark(t, a.status))
        .child(div().flex_1().truncate().text_size(12).text_color(t.foreground).child(`${a.address} · ${a.title}`))
        .child(this.button(t, `focus-${a.address}`, "Открыть агента", false, () => run("agent.focus", { terminal: a.address })))))
      .when(task.status === "todo" && Boolean(b), (el) => el.child(h_flex().pt(14).gap(8).items_center()
        .child(this.button(t, "launch", "Запустить", true, () => run("tab.new", launchArgs(b, task))))
        .when(blocked, (el) => el.child(div().text_size(11.5).text_color(t.muted).child("заблокирована: /task откажет")))));
  }

  header(t) {
    const b = this.board();
    return v_flex().gap(6).px(14).pt(12).pb(8)
      .child(h_flex().gap(8).items_center()
        .child(div().text_size(14).font_semibold().text_color(t.foreground).child(b ? `Kanban · ${b.title ?? b.board_id}` : "Kanban"))
        .when(this.boards.length > 1, (el) => el.children(this.boards.map((x) =>
          h_flex().id(`board-${x.board_id}`).h(22).px(8).items_center().rounded(6).cursor_pointer().text_size(11.5)
            .bg(x.board_id === this.current ? t.selected : t.raised).text_color(t.foreground)
            .on_click((_e, cx) => this.switchBoard(x.board_id, cx)).child(x.title ?? x.board_id)))))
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
    const task = this.tasks.find((x) => x.id === this.selected);
    return root.child(h_flex().flex_1().min_h(0).items_stretch()
      .child(h_flex().id("columns").flex_1().min_w(0).min_h(0).items_stretch().gap(10).px(14).pb(14)
        .children(keys.map((k) => this.column(t, k, cols[k], agents))))
      .when(Boolean(task), (el) => el.child(this.details(t, task, agents.get(task.id) ?? []))));
  }
}
