import { expect, test } from 'claude-code/testing'

import { order, sections, step } from '../hooks/register'

const BOARD = {
  board_id: 'b',
  title: 'Бэк',
  folder: '/p',
  config: '/p/.kanban',
  socket: '/run/k.sock',
}
const TASKS = [
  {
    id: 'a-1',
    domain: 'a',
    title: 'Первая',
    status: 'todo',
    blocked_by: [],
    note: 'что сделать',
    acceptance: [
      { text: 'работает', check: 'tests/t.py::ok', state: 'met' },
      { text: 'задокументировано', check: null, state: 'open' },
    ],
  },
  { id: 'a-2', domain: 'a', title: 'Вторая', status: 'done', blocked_by: [], note: '' },
]
const PANE = {
  title: 'Kanban',
  isFocused: false,
  bodyColumns: 60,
  placement: 'dock',
  scroll: { top: 0, bodyRows: 40, contentRows: 40 },
} as never

function ran(stdout: string) {
  // Ответ op-события снизу — `{ value }`.
  return { value: { exitCode: 0, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false } }
}

for (const surface of ['terminal', 'desktop'] as const) {
  test(`list, filter, card and take on ${surface}`, async ($, on) => {
    const runs: string[][] = []
    const fetched: string[] = []
    const taken: string[] = []
    on('session.start', (_$, e) => ({ cwd: e.cwd }))
    on('command.register', (_$, e) => ({ value: { command: e.name } }))
    on('process.run', (_$, e) => {
      runs.push([...e.argv])
      return ran(e.argv.includes('boards') ? JSON.stringify([BOARD]) : '')
    })
    on('http.fetch', (_$, e) => {
      fetched.push(`${e.url} ${e.init?.socketPath}`)
      if (e.url.endsWith('/board')) {
        const text = JSON.stringify({ seq: 1, dump: { meta: {}, domains: [], tasks: TASKS } })
        return { value: { status: 200, ok: true, headers: {}, text } }
      }
      // Long-poll: событий нет, ответ не приходит до конца теста.
      return new Promise(() => {})
    })
    on('command.run', { command: 'task' }, (_$, e) => {
      taken.push(e.args)
      return { text: 'ok' }
    })

    await $.session.start({ cwd: '/p/src', surface, isInteractive: true })
    const ui = await $.ui.mount({ plugin: 'kanban', surface, component: 'Pane', requestId: 'kanban', props: PANE })
    // Доска грузится фоном после session.start: каждый find отдаёт ход этой работе.
    for (let i = 0; i < 200 && (await ui.find({ key: 'task:a-1' })) === undefined; i++) {}

    expect(runs).toEqual([
      ['kanban', 'daemon', 'ensure'],
      ['kanban', 'boards', '--json'],
    ])
    expect(fetched[0]).toBe('http://kanban/board /run/k.sock')
    expect((await ui.find({ key: 'task:a-1' }))?.text).toContain('a-1  Первая')
    expect(await ui.find({ text: /^TODO · 1/ })).toBeDefined()
    expect(await ui.find({ text: '1/2' })).toBeDefined()

    // done свёрнут по умолчанию; заголовок секции разворачивает его.
    expect(await ui.find({ key: 'task:a-2' })).toBeUndefined()
    expect((await ui.find({ key: 'fold:done' }))?.text).toContain('DONE · 1 ▸')
    await ui.press({ key: 'fold:done' })
    expect(await ui.find({ key: 'task:a-2' })).toBeDefined()

    expect((await ui.find({ key: 'filter:todo' }))?.text).toContain('todo 1')
    await ui.press({ key: 'filter:todo' })
    expect(await ui.find({ key: 'task:a-2' })).toBeUndefined()
    expect(await ui.find({ key: 'fold:todo' })).toBeUndefined()

    await ui.press({ key: 'task:a-1' })
    expect(await ui.find({ text: /░ 1\/2$/ })).toBeDefined()
    expect(await ui.find({ text: /✓ 1\. работает/ })).toBeDefined()
    expect(await ui.find({ text: /○ 2\. задокументировано/ })).toBeDefined()

    await ui.press({ key: 'take' })
    expect(taken).toEqual(['a-1'])

    await ui.press({ key: 'back' })
    expect(await ui.find({ key: 'task:a-1' })).toBeDefined()
  })
}

const ROWS = [
  { id: 'b-1', domain: 'b', title: 'Один', status: 'todo', blocked_by: [], note: '' },
  { id: 'b-2', domain: 'b', title: 'Два', status: 'in_progress', blocked_by: ['b-1'], note: '' },
  { id: 'b-3', domain: 'b', title: 'Три', status: 'done', blocked_by: [], note: '' },
]

// Кит не доводит $.ui.focus до моков теста, поэтому обход j/k проверяется на чистых функциях.
test('j/k walk visible rows and skip collapsed sections', () => {
  const ids = order(sections(ROWS, 'all', ['done']))
  expect(ids).toEqual(['b-1', 'b-2'])
  expect(step(ids, null, 1)).toBe('b-1')
  expect(step(ids, null, -1)).toBe('b-2')
  expect(step(ids, 'b-1', 1)).toBe('b-2')
  expect(step(ids, 'b-2', 1)).toBe('b-2')
  expect(step(ids, 'b-1', -1)).toBe('b-1')
  expect(step(ids, 'b-3', 1)).toBe('b-1')
  expect(order(sections(ROWS, 'done', ['done']))).toEqual(['b-3'])
})

test('a row with an open blocker is marked', async ($, on) => {
  const rows = ROWS
  on('session.start', (_$, e) => ({ cwd: e.cwd }))
  on('command.register', (_$, e) => ({ value: { command: e.name } }))
  on('process.run', (_$, e) => ran(e.argv.includes('boards') ? JSON.stringify([BOARD]) : ''))
  on('http.fetch', (_$, e) => {
    if (e.url.endsWith('/board')) {
      const text = JSON.stringify({ seq: 1, dump: { meta: {}, domains: [], tasks: rows } })
      return { value: { status: 200, ok: true, headers: {}, text } }
    }
    return new Promise(() => {})
  })
  await $.session.start({ cwd: '/p', surface: 'terminal', isInteractive: true })
  const ui = await $.ui.mount({ plugin: 'kanban', surface: 'terminal', component: 'Pane', requestId: 'kanban', props: PANE })
  for (let i = 0; i < 200 && (await ui.find({ key: 'task:b-1' })) === undefined; i++) {}

  // Блокер b-1 не done: строка b-2 помечена ⊘.
  expect(await ui.findAll({ type: 'Text', text: '⊘' })).toHaveLength(1)
})

test('q on the card goes back', async ($, on) => {
  on('session.start', (_$, e) => ({ cwd: e.cwd }))
  on('command.register', (_$, e) => ({ value: { command: e.name } }))
  on('process.run', (_$, e) => ran(e.argv.includes('boards') ? JSON.stringify([BOARD]) : ''))
  on('http.fetch', (_$, e) => {
    if (e.url.endsWith('/board')) {
      const text = JSON.stringify({ seq: 1, dump: { meta: {}, domains: [], tasks: TASKS } })
      return { value: { status: 200, ok: true, headers: {}, text } }
    }
    return new Promise(() => {})
  })
  await $.session.start({ cwd: '/p', surface: 'terminal', isInteractive: true })
  const ui = await $.ui.mount({ plugin: 'kanban', surface: 'terminal', component: 'Pane', requestId: 'kanban', props: PANE })
  for (let i = 0; i < 200 && (await ui.find({ key: 'task:a-1' })) === undefined; i++) {}

  await ui.press({ key: 'task:a-1' })
  const back = await ui.find({ key: 'back' })
  expect(back?.props).toMatchObject({ hotkey: 'q' })
  await ui.press({ key: 'back' })
  expect(await ui.find({ key: 'task:a-1' })).toBeDefined()
})

test('no board for cwd: /kanban explains', async ($, on) => {
  on('session.start', (_$, e) => ({ cwd: e.cwd }))
  on('command.register', (_$, e) => ({ value: { command: e.name } }))
  on('process.run', () => ran('[]'))
  await $.session.start({ cwd: '/nowhere', surface: 'terminal', isInteractive: true })
  const answer = await $.command.run({
    command: 'kanban',
    args: '',
    origin: { kind: 'composer' },
    presentation: { isFullscreen: true, columns: 160 },
  })
  expect(answer.text).toContain('доска не найдена')
})
