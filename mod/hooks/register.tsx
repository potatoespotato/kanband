// Сайдбар kanban (D8): задачи доски cwd, фильтр по статусу, карточка с acceptance, «Взять» → /task.
// Доски находит CLI (он же поднимает демон), данные идут HTTP на сокет kanband.

import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type { KanbanBoard, KanbanSort, KanbanTask, KanbanTimes } from '../types'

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
const collapsed = atom({ plugin: 'kanban', key: 'collapsed' } as const, ['done'] as string[])
const times = atom({ plugin: 'kanban', key: 'times' } as const, {} as Record<string, KanbanTimes>)
const domainOrder = atom({ plugin: 'kanban', key: 'domainOrder' } as const, [] as string[])
const domain = atom({ plugin: 'kanban', key: 'domain' } as const, null as string | null)
const sort = atom({ plugin: 'kanban', key: 'sort' } as const, 'id' as KanbanSort)
const descending = atom({ plugin: 'kanban', key: 'descending' } as const, false)

export const SORTS: readonly { value: KanbanSort; label: string }[] = [
  { value: 'id', label: 'id' },
  { value: 'created', label: 'создание' },
  { value: 'updated', label: 'изменение' },
]

/** Порядок секций в режиме `all`: done последним, он свёрнут по умолчанию. */
export const SECTIONS = ['todo', 'in_progress', 'to_merge', 'divergence', 'done'] as const

type Look = { glyph: string; color: string; label: string }

const LOOKS: Record<string, Look> = {
  todo: { glyph: '○', color: 'blue', label: 'TODO' },
  in_progress: { glyph: '◐', color: 'yellow', label: 'IN PROGRESS' },
  to_merge: { glyph: '◆', color: 'cyan', label: 'TO MERGE' },
  divergence: { glyph: '⚠', color: 'red', label: 'DIVERGENCE' },
  done: { glyph: '✓', color: 'green', label: 'DONE' },
}

function look(status: string): Look {
  return LOOKS[status] ?? { glyph: '?', color: 'gray', label: status.toUpperCase() }
}

// Поколение цикла: смена доски гасит прежний long-poll; перезагрузка модуля начинает счёт заново.
let generation = 0
// id строки под focus ring панели: от него считают j/k. Пишут move() и ui.focus (только строки задач).
let cursor: string | null = null

export function visible(rows: KanbanTask[], status: string): KanbanTask[] {
  return status === 'all' ? rows : rows.filter(t => t.status === status)
}

export function fit(text: string, width: number): string {
  return text.length <= width ? text : `${text.slice(0, Math.max(0, width - 1))}…`
}

/** Домены для табов: порядок `domains[]` дампа, затем остальные по алфавиту. */
export function domainKeys(rows: KanbanTask[], order: readonly string[]): string[] {
  const rest = [...new Set(rows.map(t => t.domain))].filter(d => !order.includes(d)).sort()
  return [...order.filter(d => rows.some(t => t.domain === d)), ...rest]
}

export function inDomain(rows: KanbanTask[], picked: string | null): KanbanTask[] {
  return picked === null ? rows : rows.filter(t => t.domain === picked)
}

const byId = new Intl.Collator(undefined, { numeric: true })

export type Arrange = {
  picked: string | null
  key: KanbanSort
  isDescending: boolean
  stamps: Record<string, KanbanTimes>
}

/** Фильтр по доменам и сортировка. Равные ключи — в порядке дампа (`position`) при любом направлении. */
export function arrange(rows: KanbanTask[], how: Arrange): KanbanTask[] {
  const position = new Map(rows.map((t, i) => [t.id, i]))
  const stamp = (t: KanbanTask): string => {
    const at = how.stamps[t.id]
    return (how.key === 'created' ? at?.created_at : at?.updated_at) ?? ''
  }
  const compare = (a: KanbanTask, b: KanbanTask): number =>
    how.key === 'id' ? byId.compare(a.id, b.id) : stamp(a) < stamp(b) ? -1 : stamp(a) > stamp(b) ? 1 : 0
  return [...inDomain(rows, how.picked)].sort(
    (a, b) => (how.isDescending ? -1 : 1) * compare(a, b) || position.get(a.id)! - position.get(b.id)!,
  )
}

export type Section = { status: string; rows: KanbanTask[]; isCollapsed: boolean; isHeaded: boolean }

/** `all` — секции по статусу, пустые скрыты; один статус — плоский список без заголовка. */
export function sections(rows: KanbanTask[], status: string, folded: readonly string[]): Section[] {
  if (status !== 'all') {
    return [{ status, rows: visible(rows, status), isCollapsed: false, isHeaded: false }]
  }
  const known: readonly string[] = SECTIONS
  const extra = [...new Set(rows.map(t => t.status).filter(s => !known.includes(s)))]
  return [...SECTIONS, ...extra]
    .map(s => ({ status: s, rows: visible(rows, s), isCollapsed: folded.includes(s), isHeaded: true }))
    .filter(s => s.rows.length > 0)
}

/** id строк в порядке отрисовки: по ним ходят j/k. */
export function order(parts: Section[]): string[] {
  return parts.flatMap(p => (p.isCollapsed ? [] : p.rows.map(t => t.id)))
}

/** Соседняя строка по `by`; фокус вне строк — первая (j) или последняя (k). */
export function step(ids: string[], current: string | null, by: 1 | -1): string | undefined {
  const at = current === null ? -1 : ids.indexOf(current)
  if (at === -1) {
    return by === 1 ? ids[0] : ids[ids.length - 1]
  }
  return ids[Math.min(ids.length - 1, Math.max(0, at + by))]
}

/** Есть блокер, который ещё не done. */
export function isBlocked(task: KanbanTask, rows: KanbanTask[]): boolean {
  return task.blocked_by.some(id => rows.find(r => r.id === id)?.status !== 'done')
}

export function bar(met: number, total: number, width: number): string {
  const full = total === 0 ? 0 : Math.round((met / total) * width)
  return `${'█'.repeat(full)}${'░'.repeat(width - full)}`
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

type Loaded = { seq: number; rows: KanbanTask[]; stamps: Record<string, KanbanTimes>; order: string[] }

async function loadBoard($: EngineInterface, board: KanbanBoard): Promise<Loaded> {
  const answer = await post<{
    seq: number
    dump: { tasks: KanbanTask[]; domains?: { key: string }[] }
    times?: Record<string, KanbanTimes>
  }>($, board, '/board', {})
  return {
    seq: answer.seq,
    rows: answer.dump.tasks,
    // Демон до created_at не отдаёт times: сортировка по времени тогда сводится к порядку дампа.
    stamps: answer.times ?? {},
    order: (answer.dump.domains ?? []).map(d => d.key),
  }
}

async function apply($: EngineInterface, loaded: Loaded): Promise<void> {
  await update($, tasks, () => loaded.rows)
  await update($, times, () => loaded.stamps)
  await update($, domainOrder, () => loaded.order)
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
      await apply($, loaded)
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
        await apply($, loaded)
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

// DEBUG(clear): временный трейс, убрать после диагностики.
async function trace($: EngineInterface, text: string): Promise<void> {
  $.ui.log(`kanban[${(await $.session.id()).slice(0, 8)}] ${text}`)
}

async function start($: EngineInterface, bin: string, cwd: string, from = 'session.start'): Promise<void> {
  await trace($, `start(${from}) cwd=${cwd}`) // DEBUG(clear)
  try {
    const found = await discover($, bin, cwd)
    await update($, boards, () => found)
    await trace($, `start(${from}) boards=${found.length} written`) // DEBUG(clear)
    $.clock.after(1_000, async () => trace($, `start(${from}) +1s boards=${(await read($, boards)).length}`)) // DEBUG(clear)
    if (found.length === 0) {
      return
    }
    restart($)
    const opened = await $.ui.open({ id: PANE, title: 'Kanban' })
    await trace($, `start(${from}) ui.open ${JSON.stringify(opened)}`) // DEBUG(clear)
  } catch (err) {
    await trace($, `start(${from}) error: ${message(err)}`) // DEBUG(clear)
    await update($, failure, () => message(err))
  }
}

async function choose($: EngineInterface, index: number): Promise<void> {
  await update($, current, () => index)
  await update($, selected, () => null)
  // У другой доски свои домены.
  await update($, domain, () => null)
  restart($)
}

/** Строки после фильтра по доменам и сортировки: из них строят секции и render, и j/k. */
async function arranged($: EngineInterface): Promise<KanbanTask[]> {
  const [rows, picked, key, isDescending, stamps] = await Promise.all([
    read($, tasks),
    read($, domain),
    read($, sort),
    read($, descending),
    read($, times),
  ])
  return arrange(rows, { picked, key, isDescending, stamps })
}

async function move($: EngineInterface, by: 1 | -1): Promise<void> {
  const [rows, status, folded] = await Promise.all([arranged($), read($, filter), read($, collapsed)])
  const target = step(order(sections(rows, status, folded)), cursor, by)
  if (target === undefined) {
    return
  }
  const moved = await $.ui.focus({ requestId: PANE, key: `task:${target}` })
  if ('deny' in moved) {
    $.ui.toast(`kanban: ${moved.deny}`)
    return
  }
  cursor = target
}

function toggle(list: string[], value: string): string[] {
  return list.includes(value) ? list.filter(s => s !== value) : [...list, value]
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

  // /clear начинает новую сессию без session.start: доску находим заново.
  on('classic.SessionStart', { source: 'clear' }, async ($, e, next) => {
    await trace($, `classic.SessionStart source=${e.source} session_id=${e.session_id.slice(0, 8)}`) // DEBUG(clear)
    const result = await next(e)
    void start($, bin, e.cwd, 'clear')
    return result
  })

  // DEBUG(clear)
  on('session.end', async ($, e, next) => {
    await trace($, `session.end reason=${e.reason} boards=${(await read($, boards)).length}`)
    return next(e)
  })

  on('command.run', { command: 'kanban' }, async $ => {
    const found = await read($, boards)
    if (found.length === 0) {
      return { text: 'Для этой папки доска не найдена: нет .kanban в корне проекта (kanban init).' }
    }
    await $.ui.open({ id: PANE, title: 'Kanban' })
    return { text: 'Доска открыта в сайдбаре.' }
  })

  on('ui.focus', { requestId: PANE }, async (_$, e, next) => {
    const result = await next(e)
    if (!('deny' in result) && e.element?.startsWith('task:')) {
      cursor = e.element.slice('task:'.length)
    }
    return result
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Button, Markdown, Text } = $.ui.resolve(e)
    const width = Math.max(20, e.props.bodyColumns)
    const [list, index, rows, status, open, err, folded, order, picked, key, isDescending, shown] =
      await Promise.all([
        read($, boards),
        read($, current),
        read($, tasks),
        read($, filter),
        read($, selected),
        read($, failure),
        read($, collapsed),
        read($, domainOrder),
        read($, domain),
        read($, sort),
        read($, descending),
        arranged($),
      ])
    const board = list[index]
    const ofDomain = inDomain(rows, picked)
    const ofStatus = visible(rows, status)
    const summary = SECTIONS.map(s => [s, visible(rows, s).length] as const)
      .filter(([, n]) => n > 0)
      .map(([s, n]) => `${n} ${s}`)
      .join(' · ')
    const rule = <Text dimColor>{'─'.repeat(width)}</Text>
    // Таб: активный — Text inverse, как кнопка под указателем; не кнопка: нажимать его незачем.
    const tab = (key: string, label: string, isActive: boolean, onPress: () => unknown, hotkey?: string) =>
      isActive ? (
        <Text key={key} inverse>{` ${label} `}</Text>
      ) : (
        <Box key={`tab:${key}`} paddingX={1}>
          {hotkey === undefined ? (
            <Button key={key} plain dimColor label={label} onPress={onPress} />
          ) : (
            <Button key={key} plain hotkey={hotkey} dimColor label={label} onPress={onPress} />
          )}
        </Box>
      )
    const header = (
      <Box flexDirection="column">
        <Box justifyContent="space-between" columnGap={1}>
          <Text bold wrap="truncate-end">
            {board === undefined ? 'Kanban' : (board.title ?? board.board_id)}
          </Text>
          <Text dimColor wrap="truncate-end">
            {summary}
          </Text>
        </Box>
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
        <Box flexWrap="wrap">
          {FILTERS.map((f, i) =>
            tab(`filter:${f}`, `${f} ${visible(ofDomain, f).length}`, f === status, () => update($, filter, () => f), String(i + 1)),
          )}
        </Box>
        {rule}
        <Box flexWrap="wrap">
          {tab('domain:all', `all ${ofStatus.length}`, picked === null, () => update($, domain, () => null))}
          {domainKeys(rows, order).map(d =>
            tab(`domain:${d}`, `${d} ${ofStatus.filter(t => t.domain === d).length}`, d === picked, () =>
              update($, domain, p => (p === d ? null : d)),
            ),
          )}
        </Box>
        {rule}
        <Box flexWrap="wrap">
          <Text dimColor>сорт:</Text>
          {SORTS.map(s => tab(`sort:${s.value}`, s.label, s.value === key, () => update($, sort, () => s.value)))}
          <Box paddingX={1}>
            <Button key="sort:dir" label={isDescending ? '↓' : '↑'} onPress={() => update($, descending, d => !d)} />
          </Box>
        </Box>
        {rule}
        {err !== null && <Text color="red">{fit(err, width * 3)}</Text>}
      </Box>
    )
    const task = open === null ? undefined : rows.find(t => t.id === open)
    if (task === undefined) {
      const parts = sections(shown, status, folded)
      const idWidth = Math.max(0, ...rows.map(t => t.id.length))
      const row = (t: KanbanTask, indent: number) => {
        const items = t.acceptance ?? []
        const progress = items.length === 0 ? '' : `${items.filter(i => i.state === 'met').length}/${items.length}`
        const mark = isBlocked(t, rows) ? { glyph: '⊘', color: 'yellow' } : look(t.status)
        const room = width - indent - 2 - (progress === '' ? 0 : progress.length + 1)
        return (
          <Box key={`row:${t.id}`} paddingLeft={indent} columnGap={1} hover={{ backgroundColor: 'gray' }}>
            <Text color={mark.color}>{mark.glyph}</Text>
            <Box flexGrow={1}>
              <Button
                key={`task:${t.id}`}
                plain
                dimColor={t.status === 'done'}
                label={fit(`${t.id.padEnd(idWidth)}  ${t.title}`, room)}
                onPress={() => update($, selected, () => t.id)}
              />
            </Box>
            {progress !== '' && <Text dimColor>{progress}</Text>}
          </Box>
        )
      }
      return (
        <Box flexDirection="column">
          {header}
          {parts.map(part => {
            const l = look(part.status)
            return (
              <Box key={`section:${part.status}`} flexDirection="column">
                {part.isHeaded && (
                  <Box columnGap={1}>
                    <Text color={l.color}>{l.glyph}</Text>
                    <Button
                      key={`fold:${part.status}`}
                      plain
                      label={`${l.label} · ${part.rows.length} ${part.isCollapsed ? '▸' : '▾'}`}
                      onPress={() => update($, collapsed, f => toggle(f, part.status))}
                    />
                  </Box>
                )}
                {!part.isCollapsed && part.rows.map(t => row(t, part.isHeaded ? 2 : 0))}
              </Box>
            )
          })}
          {parts.every(p => p.rows.length === 0) && <Text dimColor>Задач нет</Text>}
          <Box columnGap={2} marginTop={1}>
            <Button key="nav:down" plain hotkey="j" dimColor label="вниз" onPress={() => move($, 1)} />
            <Button key="nav:up" plain hotkey="k" dimColor label="вверх" onPress={() => move($, -1)} />
            <Text dimColor>⏎ открыть</Text>
          </Box>
        </Box>
      )
    }
    const items = task.acceptance ?? []
    const met = items.filter(i => i.state === 'met').length
    const canTake = task.status === 'todo' || task.status === 'in_progress'
    const blocked = isBlocked(task, rows)
    const l = look(task.status)
    const inner = Math.max(10, width - 4)
    return (
      <Box flexDirection="column">
        {header}
        <Box flexDirection="column" borderStyle="round" borderColor={l.color} paddingX={1}>
          <Text bold wrap="wrap">{`${task.id} · ${task.title}`}</Text>
          <Box columnGap={2} flexWrap="wrap">
            <Text color={l.color}>{`${l.glyph} ${task.status}`}</Text>
            {task.branch && <Text dimColor>{`⎇ ${task.branch}`}</Text>}
          </Box>
          {task.blocked_by.length > 0 && (
            <Text color={blocked ? 'yellow' : undefined} dimColor={!blocked} wrap="wrap">
              {`⊘ blocked_by: ${task.blocked_by.join(', ')}`}
            </Text>
          )}
          {task.note !== '' && (
            <Box marginTop={1}>
              <Markdown text={task.note} />
            </Box>
          )}
          <Box columnGap={1} marginTop={1}>
            <Text bold>acceptance</Text>
            <Text color={items.length > 0 && met === items.length ? 'green' : undefined}>
              {`${bar(met, items.length, 10)} ${met}/${items.length}`}
            </Text>
          </Box>
          {items.map((item, i) => (
            <Box key={`acc:${i}`} flexDirection="column">
              <Text wrap="wrap" color={item.state === 'met' ? 'green' : undefined}>
                {`${item.state === 'met' ? '✓' : '○'} ${i + 1}. ${item.text}`}
              </Text>
              {item.check !== null && <Text dimColor>{fit(`    ${item.check}`, inner)}</Text>}
            </Box>
          ))}
        </Box>
        <Box columnGap={2}>
          {canTake && (
            <Button key="take" variant="primary" label={`Взять → /${taskCommand}`} onPress={() => take($, taskCommand, task.id)} />
          )}
          <Button key="back" hotkey="q" label="Назад · q" onPress={() => update($, selected, () => null)} />
        </Box>      </Box>
    )
  })
}
