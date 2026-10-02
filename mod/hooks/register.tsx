// Сайдбар kanban (D8): задачи доски cwd, фильтр по статусу, карточка с acceptance, «Взять» → /task.
// Доски находит CLI (он же поднимает демон), данные идут HTTP на сокет kanband.

import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type { KanbanBoard, KanbanTask } from '../types'

const PANE = 'kanban'
const RETRY_MS = 5_000
/** Сколько демон держит long-poll; меньше его потолка в 30 с. */
const POLL_MS = 25_000
export const FILTERS = ['all', 'todo', 'in_progress', 'to_merge', 'done', 'divergence'] as const

const boards = atom({ plugin: 'kanban', key: 'boards' } as const, [] as KanbanBoard[])
const current = atom({ plugin: 'kanban', key: 'current' } as const, 0)
const tasks = atom({ plugin: 'kanban', key: 'tasks' } as const, [] as KanbanTask[])
const filter = atom({ plugin: 'kanban', key: 'filter' } as const, 'all')
const selected = atom({ plugin: 'kanban', key: 'selected' } as const, null as string | null)
const failure = atom({ plugin: 'kanban', key: 'error' } as const, null as string | null)

// Поколение цикла: смена доски гасит прежний long-poll; перезагрузка модуля начинает счёт заново.
let generation = 0

export function visible(rows: KanbanTask[], status: string): KanbanTask[] {
  return status === 'all' ? rows : rows.filter(t => t.status === status)
}

export function fit(text: string, width: number): string {
  return text.length <= width ? text : `${text.slice(0, Math.max(0, width - 1))}…`
}

function message(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}

async function discover($: EngineInterface, bin: string, cwd: string): Promise<KanbanBoard[]> {
  const ensured = await $.process.run([bin, 'daemon', 'ensure'], { cwd })
  if (ensured.exitCode !== 0) {
    throw new Error(`${bin} daemon ensure: ${ensured.stderr.trim() || `exit ${ensured.exitCode}`}`)
  }
  const listed = await $.process.run([bin, 'boards', '--json'], { cwd })
  if (listed.exitCode !== 0) {
    throw new Error(`${bin} boards: ${listed.stderr.trim() || `exit ${listed.exitCode}`}`)
  }
  return JSON.parse(listed.stdout) as KanbanBoard[]
}

async function post<T>($: EngineInterface, board: KanbanBoard, route: string, body: object): Promise<T> {
  const response = await $.http.fetch(`http://kanban${route}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ config: board.config, board_id: board.board_id, ...body }),
    socketPath: board.socket,
  })
  if (!response.ok) {
    let reason = `HTTP ${response.status}`
    try {
      reason = (JSON.parse(response.text) as { message?: string }).message ?? reason
    } catch {
      // Тело не JSON: остаётся код статуса.
    }
    throw new Error(`${route}: ${reason}`)
  }
  return JSON.parse(response.text) as T
}

async function loadBoard($: EngineInterface, board: KanbanBoard): Promise<{ seq: number; rows: KanbanTask[] }> {
  const answer = await post<{ seq: number; dump: { tasks: KanbanTask[] } }>($, board, '/board', {})
  return { seq: answer.seq, rows: answer.dump.tasks }
}

/** Доска целиком при открытии и после каждого события; между ними — long-poll `/events`. */
async function follow($: EngineInterface, gen: number): Promise<void> {
  while (gen === generation) {
    const board = (await read($, boards))[await read($, current)]
    if (board === undefined) {
      return
    }
    try {
      let loaded = await loadBoard($, board)
      await update($, tasks, () => loaded.rows)
      await update($, failure, () => null)
      let since = loaded.seq
      while (gen === generation) {
        const page = await post<{ events: unknown[]; last_seq: number }>($, board, '/events', {
          since,
          timeout_ms: POLL_MS,
        })
        if (gen !== generation) {
          return
        }
        if (page.events.length === 0) {
          since = page.last_seq
          continue
        }
        loaded = await loadBoard($, board)
        since = loaded.seq
        await update($, tasks, () => loaded.rows)
      }
    } catch (err) {
      await update($, failure, () => message(err))
      await $.clock.sleep(RETRY_MS)
    }
  }
}

function restart($: EngineInterface): void {
  generation += 1
  void follow($, generation)
}

async function take($: EngineInterface, command: string, id: string): Promise<void> {
  try {
    await $.command.run({ command, args: id })
  } catch (err) {
    $.ui.toast(`/${command} ${id}: ${message(err)}`)
  }
}

async function start($: EngineInterface, bin: string, cwd: string): Promise<void> {
  try {
    const found = await discover($, bin, cwd)
    await update($, boards, () => found)
    if (found.length === 0) {
      return
    }
    restart($)
    await $.ui.open({ id: PANE, title: 'Kanban' })
  } catch (err) {
    await update($, failure, () => message(err))
  }
}

async function choose($: EngineInterface, index: number): Promise<void> {
  await update($, current, () => index)
  await update($, selected, () => null)
  restart($)
}

export const register: Register = (on, options) => {
  const bin = String(options.kanban_bin ?? 'kanban')
  const taskCommand = String(options.task_command ?? 'task')

  on('session.start', async ($, e, next) => {
    await $.command.register({ name: 'kanban', description: 'Открыть доску kanban в сайдбаре' })
    const started = await next(e)
    void start($, bin, e.cwd)
    return started
  })

  on('command.run', { command: 'kanban' }, async $ => {
    const found = await read($, boards)
    if (found.length === 0) {
      return { text: 'Для этой папки доска не найдена: нет .kanban в корне проекта (kanban init).' }
    }
    await $.ui.open({ id: PANE, title: 'Kanban' })
    return { text: 'Доска открыта в сайдбаре.' }
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Button, Text } = $.ui.resolve(e)
    const width = Math.max(20, e.props.bodyColumns)
    const [list, index, rows, status, open, err] = await Promise.all([
      read($, boards),
      read($, current),
      read($, tasks),
      read($, filter),
      read($, selected),
      read($, failure),
    ])
    const header = (
      <Box flexDirection="column">
        {list.length > 1 && (
          <Box flexWrap="wrap" columnGap={1}>
            {list.map((b, i) => (
              <Button
                key={`board:${b.board_id}`}
                plain
                dimColor={i !== index}
                label={b.title ?? b.board_id}
                onPress={() => choose($, i)}
              />
            ))}
          </Box>
        )}
        <Box flexWrap="wrap" columnGap={1}>
          {FILTERS.map(f => (
            <Button key={`filter:${f}`} plain dimColor={f !== status} label={f} onPress={() => update($, filter, () => f)} />
          ))}
        </Box>
        {err !== null && <Text color="red">{fit(err, width * 3)}</Text>}
      </Box>
    )
    const task = open === null ? undefined : rows.find(t => t.id === open)
    if (task === undefined) {
      const shown = visible(rows, status)
      return (
        <Box flexDirection="column">
          {header}
          <Text dimColor>{`${shown.length} из ${rows.length}`}</Text>
          {shown.map(t => (
            <Button
              key={`task:${t.id}`}
              plain
              dimColor={t.status === 'done' || t.status === 'divergence'}
              label={fit(`${t.id}  ${t.status}  ${t.title}`, width)}
              onPress={() => update($, selected, () => t.id)}
            />
          ))}
        </Box>
      )
    }
    const items = task.acceptance ?? []
    const met = items.filter(i => i.state === 'met').length
    const canTake = task.status === 'todo' || task.status === 'in_progress'
    return (
      <Box flexDirection="column">
        {header}
        <Text bold wrap="wrap">{`${task.id} · ${task.title}`}</Text>
        <Text>{`status: ${task.status}${task.branch ? `   branch: ${task.branch}` : ''}`}</Text>
        {task.blocked_by.length > 0 && <Text color="yellow">{`blocked_by: ${task.blocked_by.join(', ')}`}</Text>}
        {task.note !== '' && <Text wrap="wrap">{task.note}</Text>}
        <Text bold>{`acceptance ${met}/${items.length}`}</Text>
        {items.map((item, i) => (
          <Box key={`acc:${i}`} flexDirection="column">
            <Text wrap="wrap" color={item.state === 'met' ? 'green' : undefined}>
              {`${item.state === 'met' ? '[x]' : '[ ]'} ${i + 1}. ${item.text}`}
            </Text>
            {item.check !== null && <Text dimColor>{fit(`    ${item.check}`, width)}</Text>}
          </Box>
        ))}
        <Box columnGap={2}>
          {canTake && (
            <Button key="take" variant="primary" label={`Взять → /${taskCommand}`} onPress={() => take($, taskCommand, task.id)} />
          )}
          <Button key="back" label="Назад" onPress={() => update($, selected, () => null)} />
        </Box>
      </Box>
    )
  })
}
