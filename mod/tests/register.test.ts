import { expect, test } from 'claude-code/testing'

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
    expect((await ui.find({ key: 'task:a-1' }))?.text).toContain('a-1  todo  Первая')
    expect(await ui.find({ key: 'task:a-2' })).toBeDefined()

    await ui.press({ key: 'filter:todo' })
    expect(await ui.find({ key: 'task:a-2' })).toBeUndefined()

    await ui.press({ key: 'task:a-1' })
    expect(await ui.find({ text: 'acceptance 1/2' })).toBeDefined()
    expect(await ui.find({ text: /\[x\] 1\. работает/ })).toBeDefined()
    expect(await ui.find({ text: /\[ \] 2\. задокументировано/ })).toBeDefined()

    await ui.press({ key: 'take' })
    expect(taken).toEqual(['a-1'])

    await ui.press({ key: 'back' })
    expect(await ui.find({ key: 'task:a-1' })).toBeDefined()
  })
}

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
