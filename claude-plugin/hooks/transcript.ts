import type { BoardFile, ConversationRow, Tail, ToolItem, ToolsRow } from '../types'

/** The bridge's folded conversation, read straight from the board; the pane never appends or parses
 *  raw transcript rows itself, so a board read twice draws the same rows twice only in place. */
export function conversationOf(b: BoardFile): ConversationRow[] {
  const rows = Array.isArray(b.conversation) ? b.conversation : []
  return rows.filter(r => r != null && (r.kind === 'user' || r.kind === 'assistant' || r.kind === 'tools')) as ConversationRow[]
}

/** One pane refresh: replace the followed conversation with the board's, never extend the last batch. */
export function tailAfter(prev: Tail, b: BoardFile): Tail | null {
  if (!prev.session) return null
  if (!b.transcript) {
    return b.said ? { ...prev, error: String(b.said) } : null
  }
  const next = typeof b.transcript?.next === 'number' ? b.transcript.next : prev.next
  return { ...prev, entries: conversationOf(b), next, error: null }
}

/** `▸ 6 tool calls (bash ×4, read ×2) · 12 thinking lines`, the TUI's own counts and wording. */
export function toolSummary(r: ToolsRow): string {
  const parts: string[] = []
  if (r.calls > 0) {
    const by = (r.by ?? [])
      .filter(x => x != null && x.n > 0)
      .map(x => `${x.name} ×${x.n}`)
      .join(', ')
    parts.push(`${r.calls} tool call${r.calls === 1 ? '' : 's'}${by ? ` (${by})` : ''}`)
  }
  if (r.thinking > 0) parts.push(`${r.thinking} thinking line${r.thinking === 1 ? '' : 's'}`)
  if ((r.failed ?? 0) > 0) parts.push(`${r.failed} failed`)
  return `▸ ${parts.join(' · ')}`
}

/** Only the live tail's run expands; an older stretch stays its one summary line. */
export function shownCalls(r: ToolsRow): ToolItem[] {
  return r.live && Array.isArray(r.items) ? r.items : []
}

export function failedCall(item: ToolItem): boolean {
  return item.state != null && item.state !== 'ok' && item.state !== 'backgrounded'
}

/** One call as a line: tool and short arg summary, never the raw JSON wrapper. */
export function callText(item: ToolItem): string {
  const arg = String(item.arg ?? '')
    .replace(/\s+/g, ' ')
    .trim()
  const bad = failedCall(item)
  const why = bad && item.why ? ` — ${String(item.why).replace(/\s+/g, ' ').trim()}` : ''
  return `${bad ? '✗' : '▸'} ${item.name ?? ''}${arg ? ` ${arg}` : ''}${why}`
}

/** One drawn row of the tail pane, in order: the prompt, the answer, a run summary or a call. */
export type TailRow = {
  kind: 'user' | 'assistant' | 'summary' | 'call'
  text: string
  failed?: boolean
}

/** Exactly what the pane draws for a conversation, so a test can read it as the operator does. */
export function tailRows(entries: ConversationRow[]): TailRow[] {
  const out: TailRow[] = []
  for (const x of entries) {
    if (x.kind === 'assistant') {
      const text = String(x.text ?? '').trim()
      if (text !== '') out.push({ kind: 'assistant', text })
    } else if (x.kind === 'user') {
      const text = String(x.text ?? '').trim()
      if (text !== '') out.push({ kind: 'user', text: `› ${text}` })
    } else {
      out.push({ kind: 'summary', text: toolSummary(x) })
      for (const c of shownCalls(x)) out.push({ kind: 'call', text: callText(c), failed: failedCall(c) })
    }
  }
  return out
}
