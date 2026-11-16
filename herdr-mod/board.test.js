import { describe, expect, test } from "bun:test";

import {
  agentsByCard,
  columns,
  editArgs,
  execError,
  hostSpaces,
  launchArgs,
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
