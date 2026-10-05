/** Доска, найденная CLI для cwd сессии (`kanban boards --json`). */
export type KanbanBoard = {
  board_id: string
  title: string | null
  folder: string
  config: string
  socket: string
}

export type KanbanAcceptance = { text: string; check: string | null; state: 'open' | 'met' }

/** Карточка в форме дампа: ядро + поля доски. */
export type KanbanTask = {
  id: string
  domain: string
  title: string
  status: string
  blocked_by: string[]
  branch?: string
  note: string
  acceptance?: KanbanAcceptance[]
  repo?: string
}

/** Время карточки из `/board` (`times`); в дамп не входит. */
export type KanbanTimes = { created_at: string; updated_at: string }

export type KanbanSort = 'id' | 'created' | 'updated'

declare module 'claude-code' {
  interface PluginState {
    kanban: {
      boards: KanbanBoard[]
      current: number
      tasks: KanbanTask[]
      filter: string
      selected: string | null
      error: string | null
      collapsed: string[]
      times: Record<string, KanbanTimes>
      /** Ключи `domains[]` дампа в его порядке. */
      domainOrder: string[]
      /** Выбранный домен; null — все. */
      domain: string | null
      sort: KanbanSort
      descending: boolean
      /** Доски в этой сессии уже искали; /clear сбрасывает. */
      searched: boolean
    }
  }
}
