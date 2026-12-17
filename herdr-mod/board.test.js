import { describe, expect, test } from "bun:test";

import {
  agentsByCard,
  columns,
  editArgs,
  execError,
  formatDate,
  NO_EPIC,
  epicOptions,
  filterTasks,
  toggle,
  multiRepo,
  sortModes,
  nextSort,
  severityRank,
  sortTasks,
  hostSpaces,
  launchArgs,
  mergeTrainArgs,
  mergeBoards,
  repoFolder,
  dbChanged,
  storageDir,
  storageFile,
  transitions,
} from "./board.js";

const BOARD = {
  board_id: "b-1",
  folder: "/p",
  config: "/p/.kanban",
  space: "s1",
  repos: { back: { path: "/p/back" }, front: { path: "/p/front" } },
};

describe("hostSpaces", () => {
  test("returns folders of local spaces that hold a kanban pane", () => {
    const panes = [
      { pane: "p1", tab: "t1", mod: "kanban" },
      { pane: "p2", tab: "t2", mod: "files" },
      { pane: "p3", tab: "t3", mod: "kanban" },
    ];
    const spaces = [
      { id: "s1", name: "a", folder: "/a", machine: null, tabs: [{ id: "t1" }] },
      { id: "s2", name: "b", folder: "/b", machine: null, tabs: [{ id: "t2" }] },
      { id: "s3", name: "c", folder: "/c", machine: "vps", tabs: [{ id: "t3" }] },
    ];
    expect(hostSpaces(panes, spaces)).toEqual([{ id: "s1", name: "a", folder: "/a" }]);
  });

  test("returns nothing when no kanban pane is open", () => {
    expect(hostSpaces([], [{ id: "s1", folder: "/a", machine: null, tabs: [] }])).toEqual([]);
  });
});

test("mergeBoards keeps the first space for a board found from two folders", () => {
  const merged = mergeBoards([
    { space: "s1", boards: [{ board_id: "x" }] },
    { space: "s2", boards: [{ board_id: "x" }, { board_id: "y" }] },
  ]);
  expect(merged).toEqual([
    { board_id: "x", space: "s1" },
    { board_id: "y", space: "s2" },
  ]);
});

describe("storageDir", () => {
  test("expands ~ and returns the folder of the database", () => {
    const text = "board_id: b\nstorage: ~/.local/share/kanban/kanban.db\nrepos:\n  storage: nested\n";
    expect(storageDir(text, "/home/u")).toBe("/home/u/.local/share/kanban");
  });

  test("strips quotes and trailing comments", () => {
    expect(storageDir('storage: "/var/k/k.db"  # db\n', "/h")).toBe("/var/k");
  });

  test("returns null without a top-level storage key or text", () => {
    expect(storageDir("repos:\n  storage: x/y.db\n", "/h")).toBeNull();
    expect(storageDir(null, "/h")).toBeNull();
  });
});

describe("dbChanged", () => {
  const file = "/h/.local/share/kanban/kanban.db";

  test("reacts to the board database and its sqlite side files", () => {
    expect(dbChanged([file], file)).toBe(true);
    expect(dbChanged(["/h/.local/share/kanban/kanban.db-wal"], file)).toBe(true);
    expect(dbChanged(["/h/.local/share/kanban/kanban.db-shm"], file)).toBe(true);
  });

  test("ignores another board's database in the same folder", () => {
    expect(dbChanged(["/h/.local/share/kanban/repka.db", "/h/.local/share/kanban/repka.db-wal"], file)).toBe(false);
    expect(dbChanged(["/h/.local/share/kanban/kanban.dbx"], file)).toBe(false);
  });

  test("reacts to the folder root, which means refresh everything", () => {
    expect(dbChanged(["/h/.local/share/kanban"], file)).toBe(true);
  });

  test("ignores an empty batch from cancel()", () => {
    expect(dbChanged([], file)).toBe(false);
  });
});

test("storageFile returns the database path with ~ expanded", () => {
  expect(storageFile("storage: ~/k/kanban.db\n", "/h")).toBe("/h/k/kanban.db");
  expect(storageFile("repos: {}\n", "/h")).toBeNull();
});

test("columns keep board order, sort ids numerically and collect unknown statuses", () => {
  const tasks = [
    { id: "a-10", status: "todo" },
    { id: "a-2", status: "todo" },
    { id: "b-1", status: "done" },
    { id: "c-1", status: "weird" },
  ];
  const out = columns(tasks);
  expect(Object.keys(out)).toEqual(["todo", "in_progress", "to_merge", "divergence", "done", "other"]);
  expect(out.todo.map((t) => t.id)).toEqual(["a-2", "a-10"]);
  expect(out.done.map((t) => t.id)).toEqual(["b-1"]);
  expect(out.other.map((t) => t.id)).toEqual(["c-1"]);
});

describe("agentsByCard", () => {
  const term = (address, labels, extra = {}) => ({ address, state: "live", status: "idle", title: address, labels, ...extra });

  test("links live terminals of this board by kanban.card, most urgent first", () => {
    const map = agentsByCard(
      [
        term("t1", { "kanban.board": "b-1", "kanban.card": "a-1" }, { status: "working" }),
        term("t2", { "kanban.board": "b-1", "kanban.card": "a-1" }, { status: "error" }),
        term("t3", { "kanban.board": "other", "kanban.card": "a-1" }),
        term("t4", { "kanban.board": "b-1", "kanban.card": "a-2" }, { state: "finished" }),
        term("t5", {}),
      ],
      "b-1",
    );
    expect([...map.keys()]).toEqual(["a-1"]);
    expect(map.get("a-1").map((a) => [a.address, a.status])).toEqual([
      ["t2", "blocked"],
      ["t1", "working"],
    ]);
  });

  test("ignores terminals without labels", () => {
    expect(agentsByCard([{ address: "t1", state: "live" }], "b-1").size).toBe(0);
  });
});

describe("repoFolder", () => {
  test("uses the card's repo", () => {
    expect(repoFolder(BOARD, { repo: "front" })).toBe("/p/front");
  });

  test("uses the only repo when the card has none", () => {
    expect(repoFolder({ ...BOARD, repos: { k: { path: "/k" } } }, {})).toBe("/k");
  });

  test("falls back to the board folder when repo is unknown and ambiguous", () => {
    expect(repoFolder(BOARD, { repo: "nope" })).toBe("/p");
    expect(repoFolder({ folder: "/p" }, {})).toBe("/p");
  });
});

test("launchArgs opens claude with /task in the board's space and the card's repo", () => {
  expect(launchArgs(BOARD, { id: "a-1", repo: "back" })).toEqual({
    name: "a-1",
    space: "s1",
    folder: "/p/back",
    argv: ["claude"],
    task: "/task a-1",
    focus: true,
  });
});

describe("transitions", () => {
  test("offers moves by status and done from any open status", () => {
    expect(transitions("todo")).toEqual(["take", "diverge", "done"]);
    expect(transitions("in_progress")).toEqual(["reset", "diverge", "done"]);
    expect(transitions("to_merge")).toEqual(["unready", "reset", "done"]);
    expect(transitions("divergence")).toEqual(["done"]);
  });

  test("offers nothing for a done card", () => {
    expect(transitions("done")).toEqual([]);
  });
});

describe("editArgs", () => {
  const task = { id: "a-1", title: "Old", note: "n", layer: "core", severity: "HIGH" };
  const fields = [
    { name: "layer", editable: true, nullable: false, choices: ["", "core", "cli"] },
    { name: "severity", editable: true, nullable: true, choices: ["HIGH", "LOW"] },
    { name: "repo", editable: false, nullable: false, choices: null },
  ];
  const draft = (over) => ({ title: "Old", note: "n", fields: { layer: "core", severity: "HIGH", repo: "x" }, ...over });

  test("returns null when nothing changed", () => {
    expect(editArgs(task, draft({}), fields)).toBeNull();
  });

  test("passes only changed title, note and fields", () => {
    const d = draft({ title: "New", note: "line1\nline2", fields: { layer: "cli", severity: "HIGH" } });
    expect(editArgs(task, d, fields)).toEqual(["edit", "a-1", "--title", "New", "--note", "line1\nline2", "--field", "layer=cli"]);
  });

  test("clears a nullable field with an empty value", () => {
    expect(editArgs(task, draft({ fields: { severity: null } }), fields)).toEqual(["edit", "a-1", "--field", "severity="]);
  });

  test("ignores a blank title and fields that are not editable", () => {
    expect(editArgs(task, draft({ title: "  ", fields: { repo: "y" } }), fields)).toBeNull();
  });

  test("treats a missing note as empty", () => {
    expect(editArgs({ id: "a-2", title: "T" }, { title: "T", note: "", fields: {} }, [])).toBeNull();
  });
});

test("execError shows the last stderr line, else the exit code", () => {
  expect(execError("list", { code: 1, stderr: "warn\nerror: board gone\n", stdout: "" })).toBe("list: error: board gone");
  expect(execError("list", { code: 2, stderr: "", stdout: "" })).toBe("list: exit 2");
});

describe("sortTasks", () => {
  const t = (id, domain, severity, created_at, updated_at) => ({ id, domain, severity, created_at, updated_at });
  const tasks = [
    t("b-2", "b", "LOW", "2026-01-03T00:00:00.000Z", "2026-01-04T00:00:00.000Z"),
    t("a-10", "a", null, "2026-01-01T00:00:00.000Z", "2026-01-09T00:00:00.000Z"),
    t("a-2", "a", "HIGH", "2026-01-02T00:00:00.000Z", "2026-01-02T00:00:00.000Z"),
    t("c-1", "c", "MEDIUM", "2026-01-02T00:00:00.000Z", "2026-01-05T00:00:00.000Z"),
  ];
  const ids = (sort) => sortTasks(tasks, sort).map((x) => x.id);

  test("domain ascending orders by domain, then by id number", () => {
    expect(ids({ key: "domain", dir: "asc" })).toEqual(["a-2", "a-10", "b-2", "c-1"]);
  });

  test("domain descending reverses domains but keeps ids ascending inside", () => {
    expect(ids({ key: "domain", dir: "desc" })).toEqual(["c-1", "b-2", "a-2", "a-10"]);
  });

  test("created descending puts newest first, ties by id", () => {
    expect(ids({ key: "created", dir: "desc" })).toEqual(["b-2", "a-2", "c-1", "a-10"]);
  });

  test("updated ascending puts oldest change first", () => {
    expect(ids({ key: "updated", dir: "asc" })).toEqual(["a-2", "b-2", "c-1", "a-10"]);
  });

  test("severity descending is HIGH, MEDIUM, LOW, then empty", () => {
    expect(ids({ key: "severity", dir: "desc" })).toEqual(["a-2", "c-1", "b-2", "a-10"]);
  });

  test("missing times sort as oldest and do not throw", () => {
    const out = sortTasks([{ id: "x-1" }, t("y-1", "y", null, "2026-01-01T00:00:00.000Z", "")], { key: "created", dir: "desc" });
    expect(out.map((x) => x.id)).toEqual(["y-1", "x-1"]);
  });

  test("does not mutate the input list", () => {
    const copy = [...tasks];
    sortTasks(tasks, { key: "severity", dir: "desc" });
    expect(tasks).toEqual(copy);
  });
});

describe("nextSort", () => {
  test("clicking the active mode flips its direction", () => {
    expect(nextSort({ key: "created", dir: "desc" }, "created")).toEqual({ key: "created", dir: "asc" });
  });

  test("clicking another mode selects it with its default direction", () => {
    expect(nextSort({ key: "created", dir: "asc" }, "domain")).toEqual({ key: "domain", dir: "asc" });
    expect(nextSort({ key: "domain", dir: "asc" }, "updated")).toEqual({ key: "updated", dir: "desc" });
  });
});

describe("severityRank", () => {
  test("ranks known levels and treats unknown or empty as zero", () => {
    expect(["HIGH", "MEDIUM", "LOW", null, "weird"].map(severityRank)).toEqual([3, 2, 1, 0, 0]);
  });
});

describe("repo sort and board repos", () => {
  test("repo ascending groups by repo, then by id", () => {
    const tasks = [{ id: "d-1", repo: "docs" }, { id: "b-2", repo: "back" }, { id: "b-1", repo: "back" }, { id: "x-1" }];
    expect(sortTasks(tasks, { key: "repo", dir: "asc" }).map((t) => t.id)).toEqual(["x-1", "b-1", "b-2", "d-1"]);
  });

  test("multiRepo is true only for boards with more than one repo", () => {
    expect(multiRepo({ repos: { back: {}, docs: {} } })).toBe(true);
    expect(multiRepo({ repos: { kanban: {} } })).toBe(false);
    expect(multiRepo({})).toBe(false);
    expect(multiRepo(null)).toBe(false);
  });

  test("sortModes hides repo on single-repo boards", () => {
    expect(sortModes({ repos: { a: {}, b: {} } })).toEqual(["domain", "repo", "created", "updated", "severity"]);
    expect(sortModes({ repos: { a: {} } })).toEqual(["domain", "created", "updated", "severity"]);
  });
});

describe("formatDate", () => {
  test("formats an ISO time as a local dd.mm.yyyy date", () => {
    expect(formatDate("2026-03-05T12:00:00.000Z")).toBe("05.03.2026");
  });

  test("returns an empty string for missing or broken values", () => {
    expect([undefined, "", "not a date"].map(formatDate)).toEqual(["", "", ""]);
  });
});

describe("mergeTrainArgs", () => {
  test("opens merge-train in the board folder with the selected board id", () => {
    expect(mergeTrainArgs(BOARD)).toEqual({
      name: "merge-train",
      space: "s1",
      folder: "/p",
      argv: ["claude"],
      task: "/merge-train --board b-1",
      focus: true,
    });
  });
});

describe("board filter", () => {
  const tasks = [
    { id: "a-1", title: "Импорт пользователей", note: "", epic: "tooling" },
    { id: "a-2", title: "Fix login", note: "падает на NEO4J", epic: "events" },
    { id: "b-1", title: "Docs", note: "", epic: null },
    { id: "b-2", title: "Other" },
  ];
  const ids = (filter) => filterTasks(tasks, filter).map((t) => t.id);

  test("no filter keeps every card", () => {
    expect(ids({})).toEqual(["a-1", "a-2", "b-1", "b-2"]);
    expect(ids({ query: "  ", epics: [] })).toEqual(["a-1", "a-2", "b-1", "b-2"]);
  });

  test("several epics match as OR; NO_EPIC matches null and missing", () => {
    expect(ids({ epics: ["tooling", "events"] })).toEqual(["a-1", "a-2"]);
    expect(ids({ epics: [NO_EPIC] })).toEqual(["b-1", "b-2"]);
    expect(ids({ epics: ["events", NO_EPIC] })).toEqual(["a-2", "b-1", "b-2"]);
  });

  test("query is a case-insensitive substring of id, title or note", () => {
    expect(ids({ query: "ИМПОРТ" })).toEqual(["a-1"]);
    expect(ids({ query: "neo4j" })).toEqual(["a-2"]);
    expect(ids({ query: "b-" })).toEqual(["b-1", "b-2"]);
  });

  test("query and epics combine as AND", () => {
    expect(ids({ query: "a-", epics: ["events"] })).toEqual(["a-2"]);
    expect(ids({ query: "docs", epics: ["events"] })).toEqual([]);
  });

  test("epicOptions: choices of the epic field, else card values, else nothing", () => {
    expect(epicOptions({ fields: [{ name: "epic", choices: ["x", "y"] }] }, tasks)).toEqual(["x", "y"]);
    expect(epicOptions({ fields: [{ name: "epic", choices: null }] }, tasks)).toEqual(["events", "tooling"]);
    expect(epicOptions({ fields: [{ name: "layer" }] }, tasks)).toEqual([]);
    expect(epicOptions(null, tasks)).toEqual([]);
  });

  test("toggle adds a missing value and removes a present one", () => {
    expect(toggle(["a"], "b")).toEqual(["a", "b"]);
    expect(toggle(["a", "b"], "a")).toEqual(["b"]);
  });
});
